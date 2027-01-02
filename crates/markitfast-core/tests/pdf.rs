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
    fn form_fonts_shadow_page_fonts_without_hiding_the_others() {
        let stream = |dict: &str, content: &str| {
            format!(
                "<< {dict} /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes()
        };
        let pdf = assemble_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources \
              << /Font << /F1 5 0 R /F2 5 0 R >> /XObject << /X 7 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
            stream("", "/X Do BT /F1 12 Tf 72 600 Td (A after the form) Tj ET"),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
              /Encoding << /Differences [65 /B] >> >>"
                .to_vec(),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 612 792] \
                 /Resources << /Font << /F1 6 0 R >> >>",
                "BT /F1 12 Tf 72 720 Td (A own) Tj ET BT /F2 12 Tf 72 660 Td (A inherited) Tj ET",
            ),
        ]);
        let markdown = MarkItFast::new()
            .convert_bytes(&pdf, &StreamInfo::with_extension(".pdf"))
            .unwrap()
            .markdown;
        for expected in ["B own", "A inherited", "A after the form"] {
            assert!(markdown.contains(expected), "{expected}: {markdown:?}");
        }
    }

    /// A page whose only font is composite and uses `cmap` as its `/ToUnicode` map.
    fn pdf_with_cmap(cmap: &str) -> Vec<u8> {
        let content = "BT /F1 12 Tf 72 720 Td <00010002> Tj ET";
        assemble_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H /ToUnicode 6 0 R \
              /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /X >>] >>"
                .to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
                .to_vec(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()).into_bytes(),
        ])
    }

    #[test]
    fn tounicode_ranges_cannot_amplify_memory() {
        let pdf = StreamInfo::with_extension(".pdf");
        // One range whose long destination would be copied for 65,536 codes.
        let long = format!(
            "beginbfrange <0000> <FFFF> <{}> endbfrange",
            "0041".repeat(50_000)
        );
        assert!(
            MarkItFast::new()
                .convert_bytes(&pdf_with_cmap(&long), &pdf)
                .is_ok()
        );

        // Many short ranges that together describe about 13 million mappings.
        let many = format!(
            "beginbfrange {} endbfrange",
            "<0000> <FFFF> <0041> ".repeat(200)
        );
        let err = MarkItFast::new()
            .convert_bytes(&pdf_with_cmap(&many), &pdf)
            .unwrap_err();
        assert!(matches!(err, Error::PdfLimitExceeded(_)), "{err:?}");
        assert!(err.is_terminal());

        let normal = "beginbfrange <0001> <0002> <0041> endbfrange";
        let res = MarkItFast::new()
            .convert_bytes(&pdf_with_cmap(normal), &pdf)
            .unwrap();
        assert_eq!(res.markdown, "AB");
    }

    /// Object 9 lives in an object stream. Page one names it as a font, and it is also
    /// the `/Length` of page two's content, so it must still be readable afterwards.
    #[test]
    fn object_stream_member_used_twice_keeps_later_pages() {
        let two = "BT /F 12 Tf 72 720 Td (page two text) Tj ET";
        let one = "BT /F 12 Tf 72 720 Td (page one text) Tj ET";
        let member = format!("9 0 {}", two.len());
        let bodies = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F 5 0 R /Z 9 0 R >> >> >>"
                .to_string(),
            format!("<< /Length {} >>stream\n{one}\nendstream", one.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 7 0 R \
             /Resources << /Font << /F 5 0 R >> >> >>"
                .to_string(),
            format!("<< /Length 9 0 R >>stream\n{two}\nendstream"),
            format!(
                "<< /Type /ObjStm /N 1 /First 4 /Length {} >>stream\n{member}\nendstream",
                member.len()
            ),
        ];
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut rows = vec![[0u8; 6]];
        for (idx, body) in bodies.iter().enumerate() {
            let [a, b, c, d] = u32::try_from(out.len()).unwrap().to_be_bytes();
            rows.push([1, a, b, c, d, 0]);
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        rows.push([2, 0, 0, 0, 8, 0]); // object 9 is member 0 of object stream 8
        let startxref = out.len();
        let [a, b, c, d] = u32::try_from(startxref).unwrap().to_be_bytes();
        rows.push([1, a, b, c, d, 0]);
        let table = rows.concat();
        out.extend_from_slice(
            format!(
                "10 0 obj\n<< /Type /XRef /Size 11 /W [1 4 1] /Root 1 0 R /Length {} >>stream\n",
                table.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&table);
        out.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{startxref}\n%%EOF").as_bytes(),
        );

        let res = MarkItFast::new()
            .convert_bytes(&out, &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert_eq!(res.markdown, "page one text\n\npage two text");
    }

    /// The middle of the clear strip between these columns scores as a table, while other
    /// positions in the same strip score as prose.
    #[test]
    fn uneven_prose_columns_are_not_turned_into_a_table() {
        let lines = [
            (50, 720, "lorem 42 amet, A 42 lorem A sit "),
            (302, 720, "(n) Ipsum A dolor-42 Ipsum (n) (n) "),
            (50, 707, "(n) (n) "),
            (307, 707, "lorem Az"),
            (50, 698, "lorem amet, Ipsum dolor-A sit Ipsum A dolor-"),
            (301, 698, "sit sit amet, "),
            (50, 684, "lorem sit (q) Ipsum amet, "),
            (306, 684, "lorem 42 sit "),
            (50, 672, "dolor-sit dolor-dolor-sit (q) A Ipsum "),
            (304, 672, "(q) (q) 42 dolor-dolor-42 A amet, "),
            (50, 660, "(n) "),
            (303, 660, "sit Ipsum lorem "),
        ];
        let content: String = lines
            .iter()
            .map(|(x, y, text)| format!("BT /F1 10 Tf {x} {y} Td ({text}) Tj ET\n"))
            .collect();
        let pdf = assemble_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
                .to_vec(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        ]);
        let res = MarkItFast::new()
            .convert_bytes(&pdf, &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert!(!res.markdown.contains("| --- |"), "{}", res.markdown);
    }

    fn rotated_pdf(rotation: i32, content: &str) -> Vec<u8> {
        assemble_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {rotation} /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>").into_bytes(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ])
    }

    #[test]
    fn page_rotation_preserves_reading_order_and_filters_margin_stamps() {
        let md = MarkItFast::new();
        let info = StreamInfo::with_extension("pdf");
        let content = "BT /F1 12 Tf 72 700 Td (Second line) Tj 0 18 Td (First line) Tj \
                       0 1 -1 0 20 300 Tm (Stamp) Tj ET";
        for rotation in [0, 90, 180, 270, -90] {
            let result = md
                .convert_bytes(&rotated_pdf(rotation, content), &info)
                .unwrap();
            assert_eq!(
                result.markdown.split_whitespace().collect::<Vec<_>>(),
                ["First", "line", "Second", "line"],
                "rotation {rotation}"
            );
        }

        // Some producers counter-rotate the text matrix for landscape pages.
        let content = "BT /F1 12 Tf 0 1 -1 0 72 100 Tm (Landscape text) Tj ET";
        let result = md.convert_bytes(&rotated_pdf(90, content), &info).unwrap();
        assert_eq!(result.markdown, "Landscape text");
    }

    #[test]
    fn page_rotation_keeps_table_rules_aligned_with_text() {
        let content = "50 600 200 60 re S 150 600 m 150 660 l S 50 630 m 250 630 l S \
                       BT /F1 12 Tf 60 640 Td (Item) Tj 100 0 Td (Qty) Tj \
                       -100 -30 Td (Tea) Tj 100 0 Td (42) Tj ET";
        let md = MarkItFast::new();
        for rotation in [90, 180, 270] {
            let result = md
                .convert_bytes(
                    &rotated_pdf(rotation, content),
                    &StreamInfo::with_extension("pdf"),
                )
                .unwrap();
            assert_eq!(
                result.markdown,
                "| Item | Qty |\n| --- | --- |\n| Tea | 42 |"
            );
        }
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

    /// A one-page PDF whose only content is an image XObject drawn over the page.
    fn image_pdf(image_dict: &str, data: &[u8]) -> Vec<u8> {
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image {image_dict} /Length {} >>\nstream\n",
            data.len()
        )
        .into_bytes();
        image.extend_from_slice(data);
        image.extend_from_slice(b"\nendstream");
        let content = b"q 612 0 0 792 0 0 cm /Im1 Do Q";
        let mut content_obj = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        content_obj.extend_from_slice(content);
        content_obj.extend_from_slice(b"\nendstream");
        assemble_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_vec(),
            image,
            content_obj,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
               /Resources << /XObject << /Im1 3 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        ])
    }

    fn scanned_fixture() -> Vec<u8> {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/pdf/sample_scanned_image.pdf"
        ))
        .to_vec()
    }

    #[test]
    fn scanned_pages_are_not_reported_by_default() {
        let res = MarkItFast::new()
            .convert_bytes(&scanned_fixture(), &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert_eq!(res.markdown, "");
        assert!(res.warnings.is_empty());
    }

    #[test]
    fn opt_in_warning_reports_scanned_pages_without_changing_markdown() {
        use markitfast_core::WarningKind;

        let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
        let res = MarkItFast::with_options(options)
            .convert_bytes(&scanned_fixture(), &StreamInfo::with_extension(".pdf"))
            .unwrap();
        assert_eq!(res.markdown, "");
        assert_eq!(res.warnings.len(), 1);
        let warning = &res.warnings[0];
        assert_eq!(warning.kind, WarningKind::ScannedPage);
        assert_eq!(warning.kind.as_str(), "scanned_page");
        assert_eq!(warning.page, Some(1));
        assert_eq!(
            warning.to_string(),
            "page 1: no text layer (scanned or image-only page); enable OCR to extract its text"
        );
    }

    #[test]
    fn opt_in_warning_is_silent_for_text_pdfs() {
        let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
        let md = MarkItFast::with_options(options);
        for name in ["sample_prose.pdf", "sample_multicolumn.pdf", "empty.pdf"] {
            let res = md.convert_file(fixtures_dir().join(name)).unwrap();
            assert!(res.warnings.is_empty(), "{name}: {:?}", res.warnings);
        }
    }

    #[test]
    fn opt_in_warning_reaches_through_zip_archives() {
        use std::io::Write as _;

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file("scans/page.pdf", opts).unwrap();
            zip.write_all(&scanned_fixture()).unwrap();
            zip.finish().unwrap();
        }
        let bytes = buf.into_inner();
        let info = StreamInfo::with_extension(".zip");

        let quiet = MarkItFast::new().convert_bytes(&bytes, &info).unwrap();
        assert!(quiet.warnings.is_empty());

        let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
        let res = MarkItFast::with_options(options)
            .convert_bytes(&bytes, &info)
            .unwrap();
        assert_eq!(res.markdown, quiet.markdown);
        assert_eq!(res.warnings.len(), 1);
        assert!(
            res.warnings[0]
                .message
                .starts_with("scans/page.pdf: page 1: no text layer"),
            "{}",
            res.warnings[0]
        );
    }

    #[test]
    fn malformed_image_pages_warn_without_panicking() {
        let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
        let md = MarkItFast::with_options(options);
        let info = StreamInfo::with_extension(".pdf");
        // Declared sizes far larger than the data, a negative width, and an unknown filter.
        for dict in [
            "/Width 4000 /Height 4000 /ColorSpace /DeviceGray /BitsPerComponent 8",
            "/Width -5 /Height 20 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            "/Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
        ] {
            let res = md
                .convert_bytes(&image_pdf(dict, &[0u8; 32]), &info)
                .unwrap();
            assert_eq!(res.markdown, "", "{dict}");
            assert_eq!(res.warnings.len(), 1, "{dict}");
        }
    }

    #[cfg(feature = "ocr")]
    mod ocr {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use markitfast_core::Result;
        use markitfast_core::converters::pdf::{
            OcrImageFormat, PdfOcrBackend, ScannedPageImage, TesseractOcr,
        };

        use super::*;

        /// Records the images it is given and returns fixed text.
        struct Recorder {
            text: &'static str,
            calls: AtomicUsize,
        }

        impl PdfOcrBackend for Recorder {
            fn recognize(
                &self,
                image: &ScannedPageImage,
                _language: Option<&str>,
            ) -> Result<String> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(image.file_format(), Some(OcrImageFormat::Png));
                let file = image
                    .to_image_file()?
                    .ok_or_else(|| Error::Conversion("no image file".into()))?;
                assert!(file.bytes.starts_with(b"\x89PNG"));
                Ok(self.text.to_string())
            }
        }

        fn recorder(text: &'static str) -> Arc<Recorder> {
            Arc::new(Recorder {
                text,
                calls: AtomicUsize::new(0),
            })
        }

        #[test]
        fn fixture_image_is_decoded_for_the_backend() {
            let backend = recorder("decoded");
            let conv = PdfConverter::with_ocr_backend(backend.clone());
            let res = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &ConversionOptions::default(),
                )
                .unwrap();
            assert_eq!(res.markdown, "decoded");
            assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
        }

        #[test]
        fn empty_ocr_result_is_reported_when_warnings_are_on() {
            let conv = PdfConverter::with_ocr_backend(recorder("  "));
            let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
            let res = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &options,
                )
                .unwrap();
            assert_eq!(res.markdown, "");
            assert_eq!(res.warnings.len(), 1);
            assert!(res.warnings[0].message.ends_with("OCR recognized no text"));
        }

        #[test]
        fn recovered_pages_produce_no_warning() {
            let conv = PdfConverter::with_ocr_backend(recorder("text"));
            let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
            let res = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &options,
                )
                .unwrap();
            assert_eq!(res.markdown, "text");
            assert!(res.warnings.is_empty());
        }

        #[test]
        fn oversized_images_hit_the_ocr_limit_before_decoding() {
            let conv = PdfConverter::with_ocr_backend(recorder("never"));
            let pdf = image_pdf(
                "/Width 40000 /Height 40000 /ColorSpace /DeviceGray /BitsPerComponent 8",
                &[0u8; 16],
            );
            let err = conv
                .convert(
                    &pdf,
                    &StreamInfo::with_extension(".pdf"),
                    &ConversionOptions::default(),
                )
                .unwrap_err();
            assert!(matches!(err, Error::PdfLimitExceeded(_)), "{err:?}");
        }

        #[test]
        fn decoded_size_must_fit_the_stream_budget() {
            let conv = PdfConverter::with_ocr_backend(recorder("never"));
            let pdf = image_pdf(
                "/Width 4000 /Height 4000 /ColorSpace /DeviceRGB /BitsPerComponent 8",
                &[0u8; 16],
            );
            let options = ConversionOptions {
                max_unpacked_bytes: 1024 * 1024,
                ..ConversionOptions::default()
            };
            let err = conv
                .convert(&pdf, &StreamInfo::with_extension(".pdf"), &options)
                .unwrap_err();
            assert!(matches!(err, Error::PdfLimitExceeded(_)), "{err:?}");
        }

        #[test]
        fn truncated_and_unsupported_images_are_skipped_with_a_reason() {
            let backend = Arc::new(TesseractOcr::new().with_executable("/nonexistent/tesseract"));
            let conv = PdfConverter::with_ocr_backend(backend);
            let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
            let pdf = image_pdf(
                "/Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
                &[0u8; 32],
            );
            // Unsupported images never reach the program, so a missing one is not an error.
            let res = conv
                .convert(&pdf, &StreamInfo::with_extension(".pdf"), &options)
                .unwrap();
            assert_eq!(res.markdown, "");
            assert!(
                res.warnings[0]
                    .message
                    .ends_with("(unsupported image encoding: JBIG2Decode)"),
                "{}",
                res.warnings[0]
            );
        }

        #[test]
        fn missing_tesseract_is_a_clear_error() {
            let backend = Arc::new(TesseractOcr::new().with_executable("/nonexistent/tesseract"));
            let conv = PdfConverter::with_ocr_backend(backend);
            let err = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &ConversionOptions::default(),
                )
                .unwrap_err();
            assert!(matches!(err, Error::MissingDependency(_)), "{err:?}");
        }

        #[test]
        fn ocr_failures_do_not_fall_back_to_text_only_output() {
            let backend = Arc::new(TesseractOcr::new().with_executable("/nonexistent/tesseract"));
            let md = MarkItFast::with_pdf_ocr_backend(ConversionOptions::default(), backend);
            let err = md
                .convert_bytes(&scanned_fixture(), &StreamInfo::with_extension(".pdf"))
                .unwrap_err();
            assert!(matches!(err, Error::MissingDependency(_)), "{err:?}");
            // Text PDFs never reach the OCR program.
            let res = md
                .convert_file(fixtures_dir().join("sample_prose.pdf"))
                .unwrap();
            assert!(res.markdown.contains("MarkItFast Technical Whitepaper"));
        }

        #[test]
        fn invalid_language_never_reaches_tesseract() {
            let conv = PdfConverter::with_ocr_backend(Arc::new(TesseractOcr::new()));
            let options = ConversionOptions::default().with_language("--psm 0");
            let err = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &options,
                )
                .unwrap_err();
            assert!(matches!(err, Error::Conversion(_)), "{err:?}");
        }

        #[test]
        fn expired_timeout_stops_before_ocr() {
            let backend = recorder("never");
            let conv = PdfConverter::with_ocr_backend(backend.clone());
            let options = ConversionOptions::default().with_timeout(Duration::ZERO);
            let err = conv
                .convert(
                    &scanned_fixture(),
                    &StreamInfo::with_extension(".pdf"),
                    &options,
                )
                .unwrap_err();
            assert!(matches!(err, Error::Timeout { .. }), "{err:?}");
            assert_eq!(backend.calls.load(Ordering::Relaxed), 0);
        }

        /// Runs only where Tesseract is installed; prints a note and passes otherwise.
        #[test]
        fn tesseract_reads_the_scanned_fixture() {
            let tesseract = TesseractOcr::new();
            if !tesseract.is_available() {
                eprintln!("note: tesseract is not on PATH; skipping the Tesseract OCR test");
                return;
            }
            let md = MarkItFast::with_pdf_ocr_backend(
                ConversionOptions::default().with_language("en"),
                Arc::new(tesseract),
            );
            let res = md
                .convert_bytes(&scanned_fixture(), &StreamInfo::with_extension(".pdf"))
                .unwrap();
            assert_eq!(res.markdown, "SCANNED PAGE NO TEXT LAYER");
            assert!(res.warnings.is_empty());
        }

        #[cfg(feature = "ocr-builtin")]
        mod builtin {
            use markitfast_core::converters::pdf::BuiltinOcr;

            use super::*;

            fn convert(
                pdf: &[u8],
                options: &ConversionOptions,
            ) -> Result<markitfast_core::DocumentConverterResult> {
                PdfConverter::with_ocr_backend(Arc::new(BuiltinOcr::new())).convert(
                    pdf,
                    &StreamInfo::with_extension(".pdf"),
                    options,
                )
            }

            #[test]
            fn reads_the_scanned_fixture() {
                let options = ConversionOptions::default().with_language("en");
                let res = convert(&scanned_fixture(), &options).unwrap();
                assert_eq!(res.markdown, "SCANNED PAGE NO TEXT LAYER");
                assert!(res.warnings.is_empty());
            }

            #[test]
            fn blank_scans_produce_no_text() {
                let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
                for (bits, data) in [(8, vec![255u8; 400 * 300]), (8, vec![0u8; 400 * 300])] {
                    let dict = format!(
                        "/Width 400 /Height 300 /ColorSpace /DeviceGray /BitsPerComponent {bits}"
                    );
                    let res = convert(&image_pdf(&dict, &data), &options).unwrap();
                    assert_eq!(res.markdown, "");
                    assert!(res.warnings[0].message.ends_with("OCR recognized no text"));
                }
            }

            #[test]
            fn encodings_it_cannot_read_are_named_in_the_warning() {
                let options = ConversionOptions::default().with_warn_on_scanned_pages(true);
                let fax_2d = "CCITTFaxDecode /DecodeParms << /K 4 /Columns 64 >>";
                for filter in ["JPXDecode", "JBIG2Decode", fax_2d] {
                    let dict = format!(
                        "/Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /{filter}"
                    );
                    let res = convert(&image_pdf(&dict, &[0u8; 32]), &options).unwrap();
                    assert_eq!(res.markdown, "");
                    let name = filter.split(' ').next().unwrap();
                    assert!(
                        res.warnings[0]
                            .message
                            .ends_with(&format!("(unsupported image encoding: {name})")),
                        "{}",
                        res.warnings[0]
                    );
                }
            }

            #[test]
            fn non_latin_languages_name_tesseract() {
                let options = ConversionOptions::default().with_language("ja");
                let err = convert(&scanned_fixture(), &options).unwrap_err();
                assert!(err.to_string().contains("--ocr=tesseract"), "{err}");
            }

            #[test]
            fn corrupt_images_are_errors_not_panics() {
                let dict = "/Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode";
                let err = convert(
                    &image_pdf(dict, b"\xFF\xD8\xFF broken"),
                    &ConversionOptions::default(),
                )
                .unwrap_err();
                assert!(
                    err.to_string().contains("page 1: built-in OCR failed"),
                    "{err}"
                );
            }
        }
    }
}
