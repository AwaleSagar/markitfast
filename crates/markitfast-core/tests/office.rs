//! Integration tests for Office document converters: DOCX, PPTX, XLSX/ODS, and XLS.
//!
//! Covers representative fixtures, golden parity checks, empty and malformed inputs,
//! ZIP-bomb / cumulative unpacked limit enforcement, `keep_data_uris`, `style_map`,
//! OMML math, footnotes/endnotes/comments, PPTX groups/charts/SVG/notes, and magic-byte
//! auto-detection without filename hints.

use std::io::{Cursor, Write as _};
use std::time::Duration;

use markitfast_core::{ConversionOptions, Error, MarkItFast, StreamInfo};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn fixture_path(rel: &str) -> String {
    format!("{}/../../tests/fixtures/{rel}", env!("CARGO_MANIFEST_DIR"))
}

fn golden_text(rel: &str) -> std::io::Result<String> {
    let path = format!(
        "{}/../../benchmarks/golden/fixtures/{rel}.md",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
}

fn build_zip(
    entries: &[(&str, &[u8], CompressionMethod)],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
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

// ---------------------------------------------------------------------------
// DOCX integration tests
// ---------------------------------------------------------------------------

#[test]
fn docx_sample_fixture_matches_golden_output() {
    let md = MarkItFast::new();
    let res = md.convert_file(fixture_path("docx/sample.docx")).unwrap();
    assert_eq!(res.title, None);

    let expected = golden_text("docx/sample.docx").unwrap();
    assert_eq!(res.markdown, expected);
}

#[test]
fn docx_keep_data_uris_embeds_base64_image() {
    let opts = ConversionOptions::default().with_keep_data_uris(true);
    let md = MarkItFast::with_options(opts);
    let res = md.convert_file(fixture_path("docx/sample.docx")).unwrap();

    assert!(
        res.markdown
            .contains("![Sample embedded badge](data:image/png;base64,iVBOR"),
        "expected full base64 PNG URI, got:\n{}",
        res.markdown
    );
    assert!(
        !res.markdown.contains("data:image/png;base64...)"),
        "truncated placeholder must not appear when keep_data_uris=true"
    );
}

#[test]
fn docx_empty_and_malformed_inputs() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("docx/empty.docx")).unwrap();
    assert_eq!(empty.markdown, "");

    let malformed = md
        .convert_file(fixture_path("docx/malformed.docx"))
        .unwrap_err();
    assert!(
        matches!(malformed, Error::Conversion(_)),
        "expected Error::Conversion on malformed.docx, got {malformed:?}"
    );

    let zero_bytes = md
        .convert_bytes(&[], &StreamInfo::with_extension(".docx"))
        .unwrap_err();
    assert!(matches!(zero_bytes, Error::Conversion(_)));
}

#[test]
fn docx_rich_features_lists_tables_notes_comments_math_and_style_map() {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
</Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes" Target="endnotes.xml"/>
  <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>
  <Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://example.org/ext.png" TargetMode="External"/>
</Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Callout"><w:name w:val="Callout"/></w:style>
  <w:style w:type="character" w:styleId="CodeChar"><w:name w:val="Code"/></w:style>
  <w:style w:styleId="MissingTypeStyle"><w:name w:val="heading 3"/></w:style>
</w:styles>"#;

    let numbering = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="-"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="decimal"/><w:start w:val="1"/><w:lvlText w:val="%2."/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;

    let footnotes = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:t>---</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>Footnote body text.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;

    let endnotes = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:endnote w:id="1"><w:p><w:r><w:t>Endnote body text.</w:t></w:r></w:p></w:endnote>
</w:endnotes>"#;

    let comments = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:comment w:id="0" w:author="Reviewer"><w:p><w:r><w:t>Needs clarification.</w:t></w:r></w:p></w:comment>
</w:comments>"#;

    let document = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="MissingTypeStyle"/></w:pPr><w:r><w:t>Section Three</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="Callout"/></w:pPr><w:r><w:t>Important callout note.</w:t></w:r></w:p>
    <w:p>
      <w:r><w:rPr><w:rStyle w:val="CodeChar"/></w:rPr><w:t>cargo test</w:t></w:r>
      <w:r><w:t xml:space="preserve"> H</w:t></w:r>
      <w:r><w:rPr><w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t></w:r>
      <w:r><w:t xml:space="preserve">O x</w:t></w:r>
      <w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3</w:t></w:r>
      <w:r><w:t xml:space="preserve"> </w:t></w:r>
      <w:r><w:rPr><w:u w:val="single"/></w:rPr><w:t>emph</w:t></w:r>
      <w:del><w:r><w:delText>DELETED</w:delText></w:r></w:del>
      <w:ins><w:r><w:t xml:space="preserve"> inserted</w:t></w:r></w:ins>
      <w:moveFrom><w:r><w:t>MOVED-INLINE</w:t></w:r></w:moveFrom>
      <w:ins><w:moveFrom><w:r><w:t>MOVED-NESTED</w:t></w:r></w:moveFrom></w:ins>
      <w:moveTo><w:r><w:t xml:space="preserve"> moved-new</w:t></w:r></w:moveTo>
      <w:r><w:footnoteReference w:id="1"/></w:r>
      <w:r><w:endnoteReference w:id="1"/></w:r>
      <w:r><w:commentReference w:id="0"/></w:r>
    </w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Top bullet</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Nested first</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Nested second</w:t></w:r></w:p>
    <w:moveFrom><w:p><w:r><w:t>MOVED-BLOCK</w:t></w:r></w:p></w:moveFrom>
    <w:tbl>
      <w:tr>
        <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Span | Pipe</w:t></w:r></w:p><w:p><w:r><w:t>Line2</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <m:oMathPara><m:oMath>
        <m:f><m:num><m:r><m:t>a+b</m:t></m:r></m:num><m:den><m:rad><m:e><m:r><m:t>2</m:t></m:r></m:e></m:rad></m:den></m:f>
      </m:oMath></m:oMathPara>
    </w:p>
    <w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Ext"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:link="rId6"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>
  </w:body>
</w:document>"#;

    // Deliberately uppercase `WORD/DOCUMENT.XML` to test case-insensitive lookup.
    let docx_bytes = build_zip(&[
        (
            "[Content_Types].xml",
            content_types,
            CompressionMethod::Deflated,
        ),
        ("_rels/.rels", root_rels, CompressionMethod::Deflated),
        (
            "word/_rels/document.xml.rels",
            doc_rels,
            CompressionMethod::Deflated,
        ),
        ("word/styles.xml", styles, CompressionMethod::Deflated),
        ("word/numbering.xml", numbering, CompressionMethod::Deflated),
        ("word/footnotes.xml", footnotes, CompressionMethod::Deflated),
        ("word/endnotes.xml", endnotes, CompressionMethod::Deflated),
        ("word/comments.xml", comments, CompressionMethod::Deflated),
        ("WORD/DOCUMENT.XML", document, CompressionMethod::Deflated),
    ])
    .unwrap();

    // Default options: comments omitted, underline uses <u>.
    let default_res = MarkItFast::new()
        .convert_bytes(&docx_bytes, &StreamInfo::with_extension(".docx"))
        .unwrap();
    assert!(default_res.markdown.contains("### Section Three"));
    assert!(default_res.markdown.contains("`cargo test`"));
    assert!(default_res.markdown.contains("H<sub>2</sub>O"));
    assert!(default_res.markdown.contains("x<sup>3</sup>"));
    assert!(default_res.markdown.contains("<u>emph</u>"));
    assert!(default_res.markdown.contains("inserted"));
    assert!(!default_res.markdown.contains("DELETED"));
    // A tracked move keeps only the destination.
    assert!(default_res.markdown.contains("moved-new"));
    assert!(
        !default_res.markdown.contains("MOVED-"),
        "{}",
        default_res.markdown
    );
    assert!(default_res.markdown.contains("* Top bullet"));
    assert!(default_res.markdown.contains("  1. Nested first"));
    assert!(default_res.markdown.contains("  2. Nested second"));
    // Headerless table emits empty header row + escaped pipe.
    assert!(default_res.markdown.contains("|  |  |\n| --- | --- |"));
    assert!(default_res.markdown.contains("| Span \\| Pipe Line2 |  |"));
    assert!(default_res.markdown.contains("$$\\frac{a+b}{\\sqrt{2}}$$"));
    assert!(default_res.markdown.contains("[[1]](#footnote-1)"));
    assert!(
        default_res
            .markdown
            .contains("1. Footnote body text. [↑](#footnote-ref-1)")
    );
    assert!(default_res.markdown.contains("[[1]](#endnote-1)"));
    assert!(
        default_res
            .markdown
            .contains("1. Endnote body text. [↑](#endnote-ref-1)")
    );
    assert!(!default_res.markdown.contains("Needs clarification."));
    assert!(!default_res.markdown.contains("ext.png"));

    // Custom style_map: maps Callout -> blockquote, u -> em, enables comments.
    let opts = ConversionOptions {
        style_map: Some(
            "p[style-name='Callout'] => blockquote\nu => em\ncomment-reference => sup\n".into(),
        ),
        ..Default::default()
    };
    let styled_res = MarkItFast::with_options(opts)
        .convert_bytes(&docx_bytes, &StreamInfo::with_extension(".docx"))
        .unwrap();
    assert!(styled_res.markdown.contains("> Important callout note."));
    assert!(styled_res.markdown.contains("*emph*"));
    assert!(styled_res.markdown.contains("[[1]](#comment-0)"));
    assert!(
        styled_res
            .markdown
            .contains("Comment [1]\n:   Needs clarification. [↑](#comment-ref-0)")
    );
}

#[test]
fn docx_enforces_unpacked_limits_zip_bomb_and_timeout() {
    let sample_bytes = std::fs::read(fixture_path("docx/sample.docx")).unwrap();

    // Tight cumulative unpacked byte cap.
    let tight_opts = ConversionOptions {
        max_unpacked_bytes: 512,
        ..Default::default()
    };
    let err = MarkItFast::with_options(tight_opts)
        .convert_bytes(&sample_bytes, &StreamInfo::with_extension(".docx"))
        .unwrap_err();
    assert!(matches!(err, Error::UnpackedLimitExceeded { limit: 512 }));
    assert!(err.is_terminal());

    // Zero timeout.
    let timeout_opts = ConversionOptions::default().with_timeout(Duration::ZERO);
    let err = MarkItFast::with_options(timeout_opts)
        .convert_bytes(&sample_bytes, &StreamInfo::with_extension(".docx"))
        .unwrap_err();
    assert!(matches!(err, Error::Timeout { .. }));

    // 1000:1 ZIP bomb inside DOCX member.
    let bomb_payload = vec![0u8; 2 * 1024 * 1024];
    let bomb_docx = build_zip(&[
        (
            "word/document.xml",
            b"<w:document><w:body/></w:document>",
            CompressionMethod::Deflated,
        ),
        (
            "word/media/bomb.bin",
            &bomb_payload,
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();
    let err = MarkItFast::new()
        .convert_bytes(&bomb_docx, &StreamInfo::with_extension(".docx"))
        .unwrap_err();
    assert!(
        matches!(err, Error::CompressionRatioExceeded { .. }),
        "expected CompressionRatioExceeded, got {err:?}"
    );
    assert!(err.is_terminal());
}

// ---------------------------------------------------------------------------
// PPTX integration tests
// ---------------------------------------------------------------------------

#[test]
fn pptx_sample_fixture_matches_golden_structure() {
    let md = MarkItFast::new();
    let res = md.convert_file(fixture_path("pptx/sample.pptx")).unwrap();
    assert_eq!(res.title, None);

    assert!(res.markdown.contains("<!-- Slide number: 1 -->"));
    assert!(res.markdown.contains("# Quarterly Benchmark Review"));
    assert!(res.markdown.contains("Pure Rust architecture"));
    assert!(res.markdown.contains("Drop-in Python API compatibility"));
    assert!(
        res.markdown
            .contains("### Notes:\nSpeaker note for slide one.")
    );

    assert!(res.markdown.contains("<!-- Slide number: 2 -->"));
    assert!(res.markdown.contains("# Throughput Results"));
    assert!(
        res.markdown
            .contains("| Format | Reference (ms) | Target (ms) |\n| --- | --- | --- |\n| DOCX | 45.0 | 2.0 |\n| XLSX | 60.0 | 2.5 |")
    );
    assert!(
        res.markdown
            .contains("### Notes:\nHighlight 20x Office speedup.")
    );

    assert!(res.markdown.contains("<!-- Slide number: 3 -->"));
    assert!(res.markdown.contains("# Visuals and Chart"));
    assert!(
        res.markdown
            .contains("![Benchmark test diagram](Picture2.jpg)")
    );
    assert!(res.markdown.contains("### Chart: Quarterly Throughput"));
    assert!(res.markdown.contains("| Category | Throughput |"));
    assert!(res.markdown.contains("| Q1 | 120.0 |"));
    assert!(res.markdown.contains("| Q2 | 240.0 |"));
    assert!(res.markdown.contains("| Q3 | 360.0 |"));
}

#[test]
fn pptx_keep_data_uris_embeds_base64_picture() {
    let opts = ConversionOptions::default().with_keep_data_uris(true);
    let md = MarkItFast::with_options(opts);
    let res = md.convert_file(fixture_path("pptx/sample.pptx")).unwrap();

    assert!(
        res.markdown
            .contains("![Benchmark test diagram](data:image/jpeg;base64,/9j/"),
        "expected base64 JPEG URI, got:\n{}",
        res.markdown
    );
}

#[test]
fn pptx_empty_and_malformed_inputs() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("pptx/empty.pptx")).unwrap();
    assert_eq!(empty.markdown, "");

    let malformed = md
        .convert_file(fixture_path("pptx/malformed.pptx"))
        .unwrap_err();
    assert!(matches!(malformed, Error::Conversion(_)));

    let zero_bytes = md
        .convert_bytes(&[], &StreamInfo::with_extension(".pptx"))
        .unwrap_err();
    assert!(matches!(zero_bytes, Error::Conversion(_)));
}

#[test]
fn pptx_slide_order_groups_svg_blip_and_empty_titles_notes() {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="svg" ContentType="image/svg+xml"/>
</Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;

    // Deliberately order slide2 BEFORE slide1 in presentation.xml.
    let pres_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst>
    <p:sldId id="256" r:id="rIdB"/>
    <p:sldId id="257" r:id="rIdA"/>
  </p:sldIdLst>
</p:presentation>"#;

    let pres_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdA" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rIdB" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>
</Relationships>"#;

    // Slide 2 (rendered first): whitespace-only title (must emit NO `#`), grouped shapes sorted by (top, left), empty notes (NO `### Notes:`).
    let slide2_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
       xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
      <p:spPr/><p:txBody><a:p><a:r><a:t>   </a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:grpSp>
      <p:nvGrpSpPr><p:cNvPr id="3" name="Group 1"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="1000"/></a:xfrm></p:grpSpPr>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="4" name="Bottom"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="100" y="500"/></a:xfrm></p:spPr>
        <p:txBody><a:p><a:r><a:t>Second in group</a:t></a:r></a:p></p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="5" name="Top"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="100" y="-100"/></a:xfrm></p:spPr>
        <p:txBody><a:p><a:r><a:t>First in group</a:t></a:r></a:p></p:txBody>
      </p:sp>
    </p:grpSp>
  </p:spTree></p:cSld>
</p:sld>"#;

    let slide2_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#;

    // Whitespace-only body + slide number placeholder (must NOT emit `### Notes:` or `"1"`).
    let empty_notes_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
         xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr>
      <p:spPr/><p:txBody><a:p><a:r><a:t>   </a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="3" name="Num"/><p:cNvSpPr/><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr>
      <p:spPr/><p:txBody><a:p><a:r><a:t>1</a:t></a:r></a:p></p:txBody>
    </p:sp>
  </p:spTree></p:cSld>
</p:notes>"#;

    // Slide 1 (rendered second): SVG blip without raster fallback.
    let slide1_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
       xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:cSld><p:spTree>
    <p:pic>
      <p:nvPicPr><p:cNvPr id="2" name="Vector 1" descr="SVG icon"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
      <p:blipFill><a:blip><a:extLst><a:ext uri="{96DAC541-7B7A-43D3-8B79-37D633B846F1}"><asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rId1"/></a:ext></a:extLst></a:blip></p:blipFill>
      <p:spPr><a:xfrm><a:off x="0" y="0"/></a:xfrm></p:spPr>
    </p:pic>
  </p:spTree></p:cSld>
</p:sld>"#;

    let slide1_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/icon.svg"/>
</Relationships>"#;

    let svg_bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";

    let pptx_bytes = build_zip(&[
        (
            "[Content_Types].xml",
            content_types,
            CompressionMethod::Deflated,
        ),
        ("_rels/.rels", root_rels, CompressionMethod::Deflated),
        (
            "ppt/presentation.xml",
            pres_xml,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            pres_rels,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/slides/slide1.xml",
            slide1_xml,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            slide1_rels,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/slides/slide2.xml",
            slide2_xml,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/slides/_rels/slide2.xml.rels",
            slide2_rels,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/notesSlides/notesSlide1.xml",
            empty_notes_xml,
            CompressionMethod::Deflated,
        ),
        ("ppt/media/icon.svg", svg_bytes, CompressionMethod::Deflated),
    ])
    .unwrap();

    let res = MarkItFast::new()
        .convert_bytes(&pptx_bytes, &StreamInfo::with_extension(".pptx"))
        .unwrap();
    let expected = "\
<!-- Slide number: 1 -->
First in group
Second in group

<!-- Slide number: 2 -->

![SVG icon](Vector1.jpg)";
    assert_eq!(res.markdown, expected);

    // With keep_data_uris=true, SVG blip resolves to data:image/svg+xml;base64,...
    let res_uri = MarkItFast::with_options(ConversionOptions::default().with_keep_data_uris(true))
        .convert_bytes(&pptx_bytes, &StreamInfo::with_extension(".pptx"))
        .unwrap();
    assert!(
        res_uri
            .markdown
            .contains("![SVG icon](data:image/svg+xml;base64,")
    );
}

#[test]
fn pptx_tab_stop_definitions_are_not_text() {
    let pres_xml = br#"<p:presentation xmlns:p="p" xmlns:r="r">
  <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
</p:presentation>"#;
    let pres_rels = br#"<Relationships>
  <Relationship Id="rId1" Type="t/slide" Target="slides/slide1.xml"/>
</Relationships>"#;
    // `a:tabLst` defines tab stops, in both the empty and expanded XML forms.
    let slide_xml = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
<p:sp><p:txBody><a:p><a:pPr><a:tabLst><a:tab pos="914400" algn="l"/><a:tab pos="1828800" algn="l"></a:tab></a:tabLst></a:pPr><a:r><a:t>Agenda</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld></p:sld>"#;

    let pptx_bytes = build_zip(&[
        (
            "ppt/presentation.xml",
            pres_xml,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            pres_rels,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/slides/slide1.xml",
            slide_xml,
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();

    let res = MarkItFast::new()
        .convert_bytes(&pptx_bytes, &StreamInfo::with_extension(".pptx"))
        .unwrap();
    assert_eq!(res.markdown, "<!-- Slide number: 1 -->\nAgenda");
}

#[test]
fn pptx_placeholders_inherit_position_from_layout_and_master() {
    let pres_xml = br#"<p:presentation xmlns:p="p" xmlns:r="r">
  <p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst>
</p:presentation>"#;
    let pres_rels = br#"<Relationships>
  <Relationship Id="rId1" Type="t/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rId2" Type="t/slide" Target="slides/slide2.xml"/>
</Relationships>"#;
    // No placeholder has its own position: the subtitle and body take theirs
    // from the layout, and the title's comes from the master through the layout.
    let slide_xml = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
<p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:p><a:r><a:t>Body</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:spPr><a:xfrm><a:off x="0" y="500"/></a:xfrm></p:spPr><p:txBody><a:p><a:r><a:t>Box</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:p><a:r><a:t>Title</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld></p:sld>"#;
    let slide_rels = br#"<Relationships>
  <Relationship Id="rId1" Type="t/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>"#;
    let layout_xml = br#"<p:sldLayout xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
<p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/></p:sp>
<p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="900"/></a:xfrm></p:spPr></p:sp>
</p:spTree></p:cSld></p:sldLayout>"#;
    let layout_rels = br#"<Relationships>
  <Relationship Id="rId1" Type="t/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>"#;
    let master_xml = br#"<p:sldMaster xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
<p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="100"/></a:xfrm></p:spPr></p:sp>
</p:spTree></p:cSld></p:sldMaster>"#;

    let entries: [(&str, &[u8]); 8] = [
        ("ppt/presentation.xml", pres_xml),
        ("ppt/_rels/presentation.xml.rels", pres_rels),
        ("ppt/slides/slide1.xml", slide_xml),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
        // A second slide on the same layout.
        ("ppt/slides/slide2.xml", slide_xml),
        ("ppt/slides/_rels/slide2.xml.rels", slide_rels),
        ("ppt/slideLayouts/slideLayout1.xml", layout_xml),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", layout_rels),
    ];
    let mut entries: Vec<_> = entries
        .iter()
        .map(|&(name, data)| (name, data, CompressionMethod::Deflated))
        .collect();
    entries.push((
        "ppt/slideMasters/slideMaster1.xml",
        master_xml,
        CompressionMethod::Deflated,
    ));
    let pptx_bytes = build_zip(&entries).unwrap();

    let res = MarkItFast::new()
        .convert_bytes(&pptx_bytes, &StreamInfo::with_extension(".pptx"))
        .unwrap();
    assert_eq!(
        res.markdown,
        "<!-- Slide number: 1 -->\n# Title\nBox\nBody\n\n\
         <!-- Slide number: 2 -->\n# Title\nBox\nBody"
    );
}

#[test]
fn pptx_enforces_unpacked_limits_and_zip_bomb_defense() {
    let sample_bytes = std::fs::read(fixture_path("pptx/sample.pptx")).unwrap();
    let tight_opts = ConversionOptions {
        max_unpacked_bytes: 1024,
        ..Default::default()
    };
    let err = MarkItFast::with_options(tight_opts)
        .convert_bytes(&sample_bytes, &StreamInfo::with_extension(".pptx"))
        .unwrap_err();
    assert!(matches!(err, Error::UnpackedLimitExceeded { limit: 1024 }));
    assert!(err.is_terminal());

    let bomb_slide = vec![b' '; 2 * 1024 * 1024];
    let bomb_pptx = build_zip(&[
        (
            "ppt/presentation.xml",
            br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            CompressionMethod::Deflated,
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
            CompressionMethod::Deflated,
        ),
        ("ppt/slides/slide1.xml", &bomb_slide, CompressionMethod::Deflated),
    ])
    .unwrap();
    let err = MarkItFast::new()
        .convert_bytes(&bomb_pptx, &StreamInfo::with_extension(".pptx"))
        .unwrap_err();
    assert!(matches!(err, Error::CompressionRatioExceeded { .. }));
    assert!(err.is_terminal());
}

// ---------------------------------------------------------------------------
// XLSX, ODS, and XLS integration tests
// ---------------------------------------------------------------------------

#[test]
fn xlsx_sample_fixture_renders_multi_sheet_gfm_tables() {
    let md = MarkItFast::new();
    let res = md.convert_file(fixture_path("xlsx/sample.xlsx")).unwrap();
    assert_eq!(res.title, None);

    let expected = "\
## Summary
| Metric | Value | Unit |
| --- | --- | --- |
| Documents | 1250 | files |
| Median Latency | 1.85 | ms |
| Notes | A \\| B | text |

## Quarterly_Data
| Quarter | Revenue | Growth |
| --- | --- | --- |
| 2024-Q1 | 100000 | 0.12 |
| 2024-Q2 | 118000 | 0.18 |
| 2024-Q3 | 142000 | 0.20 |";
    assert_eq!(res.markdown, expected);
}

#[test]
fn xlsx_empty_and_malformed_inputs() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("xlsx/empty.xlsx")).unwrap();
    assert_eq!(empty.markdown, "## Sheet");

    let malformed = md
        .convert_file(fixture_path("xlsx/malformed.xlsx"))
        .unwrap_err();
    assert!(matches!(malformed, Error::Conversion(_)));

    let zero_bytes = md
        .convert_bytes(&[], &StreamInfo::with_extension(".xlsx"))
        .unwrap_err();
    assert!(matches!(zero_bytes, Error::Conversion(_)));
}

#[test]
fn xlsx_enforces_unpacked_limits_and_zip_bomb_before_calamine() {
    let sample_bytes = std::fs::read(fixture_path("xlsx/sample.xlsx")).unwrap();
    let tight_opts = ConversionOptions {
        max_unpacked_bytes: 512,
        ..Default::default()
    };
    let err = MarkItFast::with_options(tight_opts)
        .convert_bytes(&sample_bytes, &StreamInfo::with_extension(".xlsx"))
        .unwrap_err();
    assert!(matches!(err, Error::UnpackedLimitExceeded { limit: 512 }));
    assert!(err.is_terminal());

    let bomb = vec![0u8; 2 * 1024 * 1024];
    let bomb_xlsx = build_zip(&[
        (
            "xl/workbook.xml",
            b"<workbook/>",
            CompressionMethod::Deflated,
        ),
        (
            "xl/worksheets/sheet1.xml",
            &bomb,
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();
    let err = MarkItFast::new()
        .convert_bytes(&bomb_xlsx, &StreamInfo::with_extension(".xlsx"))
        .unwrap_err();
    assert!(matches!(err, Error::CompressionRatioExceeded { .. }));
    assert!(err.is_terminal());
}

#[test]
fn ods_spreadsheet_converts_via_xlsx_converter() {
    let content_xml = br#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:spreadsheet><table:table table:name="Metrics"><table:table-row><table:table-cell office:value-type="string"><text:p>Name</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>Score</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>Pass</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string"><text:p>Alpha</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="98.5"><text:p>98.5</text:p></table:table-cell><table:table-cell office:value-type="boolean" office:boolean-value="true"><text:p>TRUE</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;

    let manifest_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
  <manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#;

    let ods_bytes = build_zip(&[
        (
            "mimetype",
            b"application/vnd.oasis.opendocument.spreadsheet",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/manifest.xml",
            manifest_xml,
            CompressionMethod::Deflated,
        ),
        ("content.xml", content_xml, CompressionMethod::Deflated),
    ])
    .unwrap();

    let res = MarkItFast::new()
        .convert_bytes(&ods_bytes, &StreamInfo::with_extension(".ods"))
        .unwrap();
    assert_eq!(
        res.markdown,
        "## Metrics\n| Name | Score | Pass |\n| --- | --- | --- |\n| Alpha | 98.5 | True |"
    );
}

#[test]
fn xls_sample_fixture_matches_golden_output() {
    let md = MarkItFast::new();
    let res = md.convert_file(fixture_path("xls/sample.xls")).unwrap();
    assert_eq!(res.title, None);

    let expected = golden_text("xls/sample.xls").unwrap();
    assert_eq!(res.markdown, expected);
}

#[test]
fn xls_empty_and_malformed_inputs() {
    let md = MarkItFast::new();

    let empty = md.convert_file(fixture_path("xls/empty.xls")).unwrap();
    assert_eq!(empty.markdown, "## EmptySheet");

    let malformed = md
        .convert_file(fixture_path("xls/malformed.xls"))
        .unwrap_err();
    assert!(matches!(malformed, Error::Conversion(_)));

    let zero_bytes = md
        .convert_bytes(&[], &StreamInfo::with_extension(".xls"))
        .unwrap_err();
    assert!(matches!(zero_bytes, Error::Conversion(_)));
}

#[test]
fn office_formats_dispatch_automatically_from_bytes_without_hints() {
    let md = MarkItFast::new();
    let cases = [
        ("docx/sample.docx", "# Architecture Specification"),
        ("pptx/sample.pptx", "<!-- Slide number: 1 -->"),
        ("xlsx/sample.xlsx", "## Quarterly_Data"),
        ("xls/sample.xls", "## Regions"),
    ];

    for (rel, expected_fragment) in cases {
        let bytes = std::fs::read(fixture_path(rel)).unwrap();
        let res = md.convert_bytes(&bytes, &StreamInfo::default()).unwrap();
        assert!(
            res.markdown.contains(expected_fragment),
            "{rel} auto-detection failed; got:\n{}",
            res.markdown
        );
    }
}

#[test]
fn docx_underlined_whitespace_embedded_style_map_omml_and_zip_casing() {
    use markitfast_core::Converter as _;
    use markitfast_core::converters::{DocxConverter, PptxConverter, XlsConverter, XlsxConverter};

    // Case-insensitive direct Converter::accepts parity.
    assert!(DocxConverter.accepts(&StreamInfo::with_extension(".DOCX")));
    assert!(PptxConverter.accepts(&StreamInfo::with_extension(".PPTX")));
    assert!(XlsxConverter.accepts(&StreamInfo::with_extension(".XLSX")));
    assert!(XlsConverter.accepts(&StreamInfo::with_extension(".XLS")));

    // Underlined whitespace preservation + embedded vs caller style map precedence + OMML functions/accents/math-italics + malformed direct body oMathPara.
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>First</w:t></w:r><w:r><w:rPr><w:u w:val="single"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r><w:r><w:t>Last</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>plain </w:t></w:r><w:r><w:rPr><w:u w:val="single"/></w:rPr><w:t>underlined</w:t></w:r></w:p>"#,
        r#"<w:p><m:oMath>"#,
        r#"<m:func><m:fName><m:r><m:t>si</m:t></m:r><m:r><m:t>n</m:t></m:r></m:fName><m:e><m:r><m:t>x</m:t></m:r></m:e></m:func>"#,
        r#"<m:r><m:t>+</m:t></m:r>"#,
        r#"<m:func><m:fName><m:r><m:t>custom</m:t></m:r><m:r><m:t>Func</m:t></m:r></m:fName><m:e><m:r><m:t>y</m:t></m:r></m:e></m:func>"#,
        r#"<m:r><m:t>+</m:t></m:r>"#,
        "<m:acc><m:accPr><m:chr m:val=\"\u{030C}\"/></m:accPr><m:e><m:r><m:t>a</m:t></m:r></m:e></m:acc>",
        "<m:acc><m:accPr><m:chr m:val=\"\u{030A}\"/></m:accPr><m:e><m:r><m:t>b</m:t></m:r></m:e></m:acc>",
        "<m:acc><m:accPr><m:chr m:val=\"\u{20EE}\"/></m:accPr><m:e><m:r><m:t>c</m:t></m:r></m:e></m:acc>",
        "<m:r><m:t>\u{210E}(\u{1D465})</m:t></m:r>",
        r#"<m:r><m:rPr/></m:r>"#,
        r#"</m:oMath></w:p>"#,
        r#"<m:oMathPara><m:oMath><m:r><m:t>x+1</m:t></m:r></m:oMath></m:oMathPara>"#,
        r#"<m:oMathPara></m:oMathPara>"#,
        r#"<oMathPara><oMath><r><t>ignored</t></r></oMath></oMathPara>"#,
        r#"<w:p><w:r><w:t>After malformed math</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let embedded_docx = build_zip(&[
        (
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        ),
        (
            "mammoth/style-map",
            b"u => em\n",
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();

    // Embedded style map overrides default u => u.
    let res_embedded = MarkItFast::new()
        .convert_bytes(&embedded_docx, &StreamInfo::with_extension(".docx"))
        .unwrap();
    assert!(res_embedded.markdown.contains("First Last"));
    assert!(res_embedded.markdown.contains("plain *underlined*"));
    assert!(!res_embedded.markdown.contains("<u>"));
    assert!(res_embedded.markdown.contains(
        "\\sin(x)+\\operatorname{customFunc}(y)+\\check{a}\\ocirc{b}\\underleftarrow{c}h(x)"
    ));
    assert!(res_embedded.markdown.contains("$$x+1$$"));
    assert!(res_embedded.markdown.contains("After malformed math"));

    // Caller style_map outranks embedded style map.
    let opts = ConversionOptions {
        style_map: Some("u => strong".into()),
        ..Default::default()
    };
    let res_caller = MarkItFast::with_options(opts)
        .convert_bytes(&embedded_docx, &StreamInfo::with_extension(".docx"))
        .unwrap();
    assert!(res_caller.markdown.contains("plain **underlined**"));

    // Mutate local file header filename casing inside sample.docx (issue #1812).
    let original = std::fs::read(fixture_path("docx/sample.docx")).unwrap();
    let expected = MarkItFast::new()
        .convert_bytes(&original, &StreamInfo::with_extension(".docx"))
        .unwrap();
    let mut mutated = original;
    let mut offset = 0usize;
    let mut patched = 0usize;
    while offset + 30 <= mutated.len() && &mutated[offset..offset + 4] == b"PK\x03\x04" {
        let fname_len = u16::from_le_bytes([mutated[offset + 26], mutated[offset + 27]]) as usize;
        let extra_len = u16::from_le_bytes([mutated[offset + 28], mutated[offset + 29]]) as usize;
        let comp_size = u32::from_le_bytes([
            mutated[offset + 18],
            mutated[offset + 19],
            mutated[offset + 20],
            mutated[offset + 21],
        ]) as usize;
        if offset + 30 + fname_len > mutated.len() {
            break;
        }
        for b in &mut mutated[offset + 30..offset + 30 + fname_len] {
            if b.is_ascii_lowercase() {
                *b = b.to_ascii_uppercase();
                patched += 1;
            }
        }
        offset = offset + 30 + fname_len + extra_len + comp_size;
    }
    assert!(patched > 0);
    let actual = MarkItFast::new()
        .convert_bytes(&mutated, &StreamInfo::with_extension(".docx"))
        .unwrap();
    assert_eq!(actual.markdown, expected.markdown);
}

#[test]
fn ragged_office_tables_are_limited_before_allocation() {
    // One wide row makes every one-cell row grow to the same width.
    const N: usize = 4_000;
    let docx = format!(
        "<w:document><w:body><w:tbl><w:tr>{}</w:tr>{}</w:tbl></w:body></w:document>",
        "<w:tc><w:p/></w:tc>".repeat(N),
        "<w:tr><w:tc><w:p/></w:tc></w:tr>".repeat(N)
    );
    let bytes = build_zip(&[(
        "word/document.xml",
        docx.as_bytes(),
        CompressionMethod::Stored,
    )])
    .unwrap();
    let err = MarkItFast::new()
        .convert_bytes(&bytes, &StreamInfo::with_extension(".docx"))
        .unwrap_err();
    assert!(
        matches!(err, Error::TablePaddingLimitExceeded { .. }),
        "{err:?}"
    );
    assert!(err.is_terminal());
}

#[test]
fn docx_omml_accents_are_not_mistaken_for_hats() {
    let cases = [
        ('\u{0305}', "overbar"),
        ('\u{0306}', "breve"),
        ('\u{20D0}', "leftharpoonaccent"),
        ('\u{20D1}', "rightharpoonaccent"),
        ('\u{20DB}', "dddot"),
        ('\u{20DC}', "ddddot"),
        ('\u{20E1}', "overleftrightarrow"),
    ];

    for (chr, command) in cases {
        let doc_xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath><m:acc><m:accPr><m:chr m:val="{chr}"/></m:accPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:acc></m:oMath></w:p></w:body></w:document>"#
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), format!("$\\{command}{{x}}$"));
    }
}

#[test]
fn docx_omml_function_names_with_limits_and_scripts() {
    let run = |t: &str| format!("<m:r><m:t>{t}</m:t></m:r>");
    let func = |name: String| {
        format!(
            "<m:func><m:fName>{name}</m:fName><m:e>{}</m:e></m:func>",
            run("x")
        )
    };
    let lim = |name: &str| {
        format!(
            "<m:limLow><m:e>{}</m:e><m:lim>{}</m:lim></m:limLow>",
            run(name),
            run("n→{0}")
        )
    };
    let sup = |name: &str| {
        format!(
            "<m:sSup><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>",
            run(name),
            run("2")
        )
    };
    let sub = format!(
        "<m:sSub><m:e>{}</m:e><m:sub>{}</m:sub></m:sSub>",
        run("log"),
        run("2")
    );
    let cases = [
        (func(lim("lim")), r"\lim_{n→\{0\}}(x)"),
        (func(lim("argmax")), r"\operatorname{argmax}_{n→\{0\}}(x)"),
        // A lone typed brace must not end the limit early.
        (
            func(format!(
                "<m:limLow><m:e>{}</m:e><m:lim>{}{}</m:lim></m:limLow>",
                run("lim"),
                run("}"),
                sup("n")
            )),
            r"\lim_{\}n^{2}}(x)",
        ),
        (func(sub), r"\log_{2}(x)"),
        (func(sup("sin")), r"\sin^{2}(x)"),
        (func(sup("f")), r"\operatorname{f}^{2}(x)"),
    ];

    for (omml, latex) in cases {
        let doc_xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>{omml}</m:oMath></w:p></w:body></w:document>"#
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), format!("${latex}$"), "{omml}");
    }
}

#[test]
fn docx_drops_table_rows_deleted_by_tracked_changes() {
    let row = |pr: &str, text: &str| format!("<w:tr>{pr}<w:tc><w:p>{text}</w:p></w:tc></w:tr>");
    let kept = |t: &str| format!("<w:r><w:t>{t}</w:t></w:r>");
    let gone = |t: &str| format!("<w:del><w:r><w:delText>{t}</w:delText></w:r></w:del>");
    let rows = [
        row("<w:trPr><w:tblHeader/></w:trPr>", &kept("Head")),
        row(r#"<w:trPr><w:del w:id="1"/></w:trPr>"#, &gone("old")),
        row(
            r#"<w:trPr><w:del w:id="2"></w:del></w:trPr>"#,
            &gone("older"),
        ),
        row(r#"<w:trPr><w:ins w:id="3"/></w:trPr>"#, &kept("new")),
    ]
    .concat();
    let doc_xml = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>{rows}</w:tbl><w:p><w:r><w:t>After</w:t></w:r></w:p></w:body></w:document>"#
    );
    let docx = build_zip(&[(
        "word/document.xml",
        doc_xml.as_bytes(),
        CompressionMethod::Deflated,
    )])
    .unwrap();

    let result = MarkItFast::new()
        .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
        .unwrap();

    assert_eq!(
        result.markdown.trim(),
        "| Head |\n| --- |\n| new |\n\nAfter"
    );
}

#[test]
fn docx_hides_the_content_of_vertically_merged_cells() {
    let cell = |pr: &str, text: &str| {
        format!("<w:tc><w:tcPr>{pr}</w:tcPr><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>")
    };
    let restart = r#"<w:vMerge w:val="restart"/>"#;
    let rows = [
        // A continuation with no cell above it starts the merge itself.
        [cell("<w:vMerge/>", "top"), cell("", "a")],
        [cell("<w:vMerge/>", "covered"), cell(restart, "b")],
        [
            cell(r#"<w:vMerge w:val="continue"></w:vMerge>"#, "covered"),
            cell("<w:vMerge/>", "covered"),
        ],
        [cell("", "c"), cell("", "d")],
    ]
    .map(|cells| format!("<w:tr>{}</w:tr>", cells.concat()))
    .concat();
    let doc_xml = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>{rows}</w:tbl></w:body></w:document>"#
    );
    let docx = build_zip(&[(
        "word/document.xml",
        doc_xml.as_bytes(),
        CompressionMethod::Deflated,
    )])
    .unwrap();

    let result = MarkItFast::new()
        .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
        .unwrap();

    assert_eq!(
        result.markdown.trim(),
        "|  |  |\n| --- | --- |\n| top | a |\n|  | b |\n|  |  |\n| c | d |"
    );
}

#[test]
fn docx_ignores_the_old_properties_of_tracked_formatting_changes() {
    // Each `*PrChange` holds the properties from before a tracked change.
    let restyled = r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:pPrChange w:id="1"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>was a heading</w:t></w:r></w:p>"#;
    let unlisted = r#"<w:p><w:pPr><w:pPrChange w:id="2"><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>was a list item</w:t></w:r></w:p>"#;
    let unbolded = r#"<w:p><w:r><w:rPr><w:rPrChange w:id="3"><w:rPr><w:b/><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>was bold</w:t></w:r></w:p>"#;
    let table = r#"<w:tbl><w:tr><w:trPr><w:trPrChange w:id="4"><w:trPr><w:tblHeader/></w:trPr></w:trPrChange></w:trPr><w:tc><w:tcPr><w:tcPrChange w:id="5"><w:tcPr><w:gridSpan w:val="2"/></w:tcPr></w:tcPrChange></w:tcPr><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
    let doc_xml = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{restyled}{unlisted}{unbolded}<w:p><w:pPr><w:pStyle w:val="Plain"/></w:pPr><w:r><w:t>plain style</w:t></w:r></w:p>{table}</w:body></w:document>"#
    );
    // A style definition records its own tracked changes the same way.
    let styles_xml = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Plain"><w:name w:val="Plain"/><w:pPr><w:pPrChange w:id="6"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr></w:style></w:styles>"#;
    let docx = build_zip(&[
        (
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        ),
        (
            "word/styles.xml",
            styles_xml.as_bytes(),
            CompressionMethod::Deflated,
        ),
    ])
    .unwrap();

    let result = MarkItFast::new()
        .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
        .unwrap();

    assert_eq!(
        result.markdown.trim(),
        "was a heading\n\nwas a list item\n\nwas bold\n\nplain style\n\n|  |\n| --- |\n| cell |"
    );
}

#[test]
fn docx_keeps_symbol_font_characters() {
    // Word stores characters from Insert > Symbol as `w:sym`, often offset by 0xF000.
    let sym =
        |font: &str, code: &str| format!(r#"<w:r><w:sym w:font="{font}" w:char="{code}"/></w:r>"#);
    let text = |t: &str| format!(r#"<w:r><w:t xml:space="preserve">{t}</w:t></w:r>"#);
    let paragraph = [
        sym("Symbol", "F061"),
        text(" "),
        sym("Symbol", "F0B3"),
        text(" 5 "),
        sym("Symbol", "B1"),
        r#"<w:r><w:sym w:font="Symbol" w:char="F0E5"></w:sym></w:r>"#.to_string(),
        // Unmapped codes, unknown fonts and bad values are dropped, as mammoth does.
        sym("Symbol", "F0E6"),
        sym("Symbol", "F010"),
        sym("No Such Font", "F061"),
        sym("Symbol", "nonsense"),
        text(" "),
        // The last codes of the table's ranges.
        sym("Symbol", "F07E"),
        sym("Symbol", "F0DF"),
        sym("Symbol", "F0F5"),
    ]
    .concat();
    let doc_xml = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{paragraph}</w:p></w:body></w:document>"#
    );
    let docx = build_zip(&[(
        "word/document.xml",
        doc_xml.as_bytes(),
        CompressionMethod::Deflated,
    )])
    .unwrap();

    let result = MarkItFast::new()
        .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
        .unwrap();

    assert_eq!(result.markdown.trim(), "α ≥ 5 ±∑ ∼⇓⌡");
}

#[test]
fn docx_omml_drops_tracked_deletions_and_move_sources() {
    let run = |t: &str| format!("<m:r><m:t>{t}</m:t></m:r>");
    let change = |tag: &str, t: &str| format!(r#"<w:{tag} w:id="1">{}</w:{tag}>"#, run(t));
    let edited = format!(
        "{}{}{}{}",
        change("del", "a"),
        change("ins", "b"),
        change("moveFrom", "c"),
        change("moveTo", "d")
    );
    let math = |inner: &str| format!("<m:oMath>{inner}</m:oMath>");
    let cases = [
        (math(&edited), "$bd$"),
        (
            math(&format!("<m:rad><m:deg/><m:e>{edited}</m:e></m:rad>")),
            r"$\sqrt{bd}$",
        ),
        // A change can also wrap a whole equation of a display block.
        (
            format!(
                r#"<m:oMathPara><w:del w:id="2">{}</w:del>{}</m:oMathPara>"#,
                math(&run("old")),
                math(&run("new"))
            ),
            "$$new$$",
        ),
    ];

    for (omml, markdown) in cases {
        let doc_xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>{omml}</w:p></w:body></w:document>"#
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), markdown, "{omml}");
    }
}

#[test]
fn docx_omml_hidden_degree_bar_position_and_group_characters() {
    let run = |t: &str| format!("<m:r><m:t>{t}</m:t></m:r>");
    let rad = |val: &str| {
        format!(
            "<m:rad><m:radPr><m:degHide{val}/></m:radPr><m:deg>{}</m:deg><m:e>{}</m:e></m:rad>",
            run("3"),
            run("x")
        )
    };
    let bar = |pr: &str| format!("<m:bar>{pr}<m:e>{}</m:e></m:bar>", run("y"));
    let group = |pr: &str| {
        format!(
            "<m:groupChr><m:groupChrPr>{pr}</m:groupChrPr><m:e>{}</m:e></m:groupChr>",
            run("z")
        )
    };
    let frac = |pr: &str| {
        format!(
            "<m:f>{pr}<m:num>{}</m:num><m:den>{}</m:den></m:f>",
            run("n"),
            run("k")
        )
    };
    let nary = |pr: &str| {
        format!(
            "<m:nary><m:naryPr><m:chr m:val=\"∑\"/>{pr}</m:naryPr><m:sub>{}</m:sub><m:sup>{}</m:sup><m:e>{}</m:e></m:nary>",
            run("a"),
            run("b"),
            run("i")
        )
    };
    let cases = [
        (nary(""), r"\sum_{a}^{b} i"),
        (nary("<m:subHide/>"), r"\sum^{b} i"),
        (nary(r#"<m:supHide m:val="1"></m:supHide>"#), r"\sum_{a} i"),
        (
            nary(r#"<m:subHide m:val="0"/><m:supHide m:val="off"/>"#),
            r"\sum_{a}^{b} i",
        ),
        (frac(""), r"\frac{n}{k}"),
        (
            frac(r#"<m:fPr><m:type m:val="noBar"/></m:fPr>"#),
            r"\genfrac{}{}{0pt}{}{n}{k}",
        ),
        (
            frac(r#"<m:fPr><m:type m:val="noBar"></m:type></m:fPr>"#),
            r"\genfrac{}{}{0pt}{}{n}{k}",
        ),
        (rad(""), r"\sqrt{x}"),
        (rad(r#" m:val="on""#), r"\sqrt{x}"),
        (rad(r#" m:val="0""#), r"\sqrt[3]{x}"),
        (bar(""), r"\underline{y}"),
        (bar("<m:barPr><m:ctrlPr/></m:barPr>"), r"\underline{y}"),
        (
            bar(r#"<m:barPr><m:pos m:val="top"/></m:barPr>"#),
            r"\overline{y}",
        ),
        (group(""), r"\underbrace{z}"),
        (
            group(r#"<m:chr m:val="⏞"/><m:pos m:val="top"/>"#),
            r"\overbrace{z}",
        ),
        (
            group(r#"<m:chr m:val="→"/><m:pos m:val="top"/>"#),
            r"\overset{\rightarrow}{z}",
        ),
        (
            group(r#"<m:chr m:val="⇔"></m:chr>"#),
            r"\underset{\Leftrightarrow}{z}",
        ),
        (group(r#"<m:chr m:val="↦"/>"#), r"\underset{↦}{z}"),
        (group(r#"<m:chr m:val="}"/>"#), "z"),
        (group(r#"<m:chr m:val=""/>"#), "z"),
    ];

    for (omml, latex) in cases {
        let doc_xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>{omml}</m:oMath></w:p></w:body></w:document>"#
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), format!("${latex}$"), "{omml}");
    }
}

#[test]
fn docx_text_box_content_follows_its_anchor_paragraph_once() {
    let para = |s: &str| format!("<w:p><w:r><w:t>{s}</w:t></w:r></w:p>");
    let content = |s: &str| format!("<w:txbxContent>{}</w:txbxContent>", para(s));
    let drawing = |s: &str| {
        format!(
            "<w:drawing><wp:anchor><wps:txbx>{}</wps:txbx></wp:anchor></w:drawing>",
            content(s)
        )
    };
    let pict = |s: &str| {
        format!(
            "<w:pict><v:shape><v:textbox>{}</v:textbox></v:shape></w:pict>",
            content(s)
        )
    };
    let alternate = |choice: &str, fallback: &str| {
        format!(
            "<mc:AlternateContent><mc:Choice>{choice}</mc:Choice>\
             <mc:Fallback>{fallback}</mc:Fallback></mc:AlternateContent>"
        )
    };
    let anchored = |inner: &str| {
        format!(
            "<w:p><w:r><w:t>before </w:t></w:r><w:r>{inner}</w:r><w:r><w:t>after</w:t></w:r></w:p>"
        )
    };
    let cases = [
        (
            anchored(&alternate(&drawing("boxed"), &pict("boxed"))),
            "before after\n\nboxed",
        ),
        (anchored(&pict("legacy")), "before after\n\nlegacy"),
        // A choice with nothing readable still uses its fallback.
        (
            anchored(&alternate("<w:drawing/>", &pict("spare"))),
            "before after\n\nspare",
        ),
        (
            format!(
                "<w:tbl><w:tr><w:tc>{}</w:tc></w:tr></w:tbl>",
                anchored(&drawing("cell"))
            ),
            "|  |\n| --- |\n| before after cell |",
        ),
    ];

    for (body, expected) in cases {
        let doc_xml = format!("<w:document><w:body>{body}</w:body></w:document>");
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), expected, "{body}");
    }
}

#[test]
fn docx_deeply_nested_wrappers_do_not_overflow_the_stack() {
    let nest = |tag: &str, inner: &str| {
        let open = format!("<w:{tag}>").repeat(50_000);
        let close = format!("</w:{tag}>").repeat(50_000);
        format!("{open}{inner}{close}")
    };
    let cases = [
        // Block content is kept at any depth.
        (
            nest("sdtContent", "<w:p><w:r><w:t>deep</w:t></w:r></w:p>"),
            "deep\n\ntail",
        ),
        // Links past the inline depth limit are skipped.
        (
            format!(
                "<w:p>{}</w:p>",
                nest("hyperlink", "<w:r><w:t>deep</w:t></w:r>")
            ),
            "tail",
        ),
    ];

    for (nested, expected) in cases {
        let doc_xml = format!(
            "<w:document><w:body>{nested}<w:p><w:r><w:t>tail</w:t></w:r></w:p></w:body></w:document>"
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Stored,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), expected);
    }
}

#[test]
fn docx_bounds_relationship_data_repeated_by_references() {
    let link = r#"<w:p><w:hyperlink r:id="rId1"><w:r><w:t>a</w:t></w:r></w:hyperlink></w:p>"#;
    let drawing = r#"<w:p><w:r><w:drawing><a:blip r:embed="rId2"/></w:drawing></w:r></w:p>"#;
    let long = "x".repeat(2000);
    let rels = format!(
        r#"<Relationships><Relationship Id="rId1" Type="hyperlink" Target="https://example.com/{long}" TargetMode="External"/><Relationship Id="rId2" Type="image" Target="media/a.png"/></Relationships>"#
    );
    let image = [0_u8; 2000];

    for (reference, keep_data_uris) in [(link, false), (drawing, true)] {
        let convert = |count: usize| {
            let body = reference.repeat(count);
            let doc_xml = format!("<w:document><w:body>{body}</w:body></w:document>");
            let docx = build_zip(&[
                (
                    "word/document.xml",
                    doc_xml.as_bytes(),
                    CompressionMethod::Deflated,
                ),
                (
                    "word/_rels/document.xml.rels",
                    rels.as_bytes(),
                    CompressionMethod::Deflated,
                ),
                ("word/media/a.png", &image, CompressionMethod::Stored),
            ])
            .unwrap();
            let opts = ConversionOptions {
                max_unpacked_bytes: 64 * 1024,
                ..ConversionOptions::default().with_keep_data_uris(keep_data_uris)
            };
            MarkItFast::with_options(opts)
                .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
        };

        assert!(convert(3).unwrap().markdown.len() > 6000, "{reference}");
        let err = convert(100).unwrap_err();
        assert!(
            matches!(err, Error::UnpackedLimitExceeded { limit: 65536 }),
            "{reference}: {err}"
        );
    }
}

#[test]
fn docx_field_code_hyperlinks_keep_their_destination() {
    let fld = |kind: &str| format!(r#"<w:r><w:fldChar w:fldCharType="{kind}"/></w:r>"#);
    let instr = |s: &str| format!("<w:r><w:instrText>{s}</w:instrText></w:r>");
    let text = |s: &str| format!(r#"<w:r><w:t xml:space="preserve">{s}</w:t></w:r>"#);
    let field = |code: &str, result: &str| {
        [
            fld("begin"),
            instr(code),
            fld("separate"),
            text(result),
            fld("end"),
        ]
        .concat()
    };
    let cases = [
        (
            field(r#" HYPERLINK "https://example.com/a" "#, "site"),
            "[site](https://example.com/a)",
        ),
        (
            field(
                r#"HYPERLINK "https://example.com/" \o "a \"tip\"" \l "part""#,
                "deep",
            ),
            "[deep](https://example.com/#part)",
        ),
        (field(r#"HYPERLINK \l "_Toc1""#, "jump"), "[jump](#_Toc1)"),
        // The field code may be split across runs, and the result may hold another field.
        (
            [
                fld("begin"),
                instr("HYPER"),
                instr("LINK &quot;https://example.com/&quot;"),
                fld("separate"),
                text("page "),
                field("PAGE", "7"),
                text(" here"),
                fld("end"),
                text(" after"),
            ]
            .concat(),
            "[page 7 here](https://example.com/) after",
        ),
        (field(r#"HYPERLINK "javascript:alert(1)""#, "bad"), "bad"),
        (field("DATE", "today"), "today"),
        // A field left open links only the rest of its own paragraph.
        (
            [
                fld("begin"),
                instr(r#"HYPERLINK "https://example.com/""#),
                fld("separate"),
                text("first"),
                "</w:p><w:p>".to_string(),
                text("second"),
                fld("end"),
            ]
            .concat(),
            "[first](https://example.com/)\n\nsecond",
        ),
    ];

    for (body, expected) in cases {
        let doc_xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{body}</w:p></w:body></w:document>"#
        );
        let docx = build_zip(&[(
            "word/document.xml",
            doc_xml.as_bytes(),
            CompressionMethod::Deflated,
        )])
        .unwrap();
        let result = MarkItFast::new()
            .convert_bytes(&docx, &StreamInfo::with_extension(".docx"))
            .unwrap();
        assert_eq!(result.markdown.trim(), expected, "{body}");
    }
}
