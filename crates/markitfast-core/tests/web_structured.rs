//! Integration tests for PlainText, CSV, JSON, XML, RSS/Atom, HTML, and Wikipedia converters.

use std::path::Path;
use std::time::Duration;

use markitfast_core::converters::html::{convert_html_fragment, convert_html_str};
use markitfast_core::converters::{
    CsvConverter, HtmlConverter, JsonConverter, PlainTextConverter, RssConverter,
    WikipediaConverter, XmlConverter,
};
use markitfast_core::{
    ConversionOptions, Converter, Error, MarkItFast, PRIORITY_GENERIC_FILE_FORMAT, StreamInfo,
};

fn fixture_path(rel: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(rel)
}

fn golden_text(rel: &str) -> std::io::Result<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../benchmarks/golden/fixtures")
        .join(format!("{rel}.md"));
    std::fs::read_to_string(path)
}

#[test]
fn html_keeps_the_space_inside_a_whitespace_only_inline_element() {
    // Word, mail clients and syntax highlighters often wrap a space on its own.
    for (html, expected) in [
        ("<p>foo<span> </span>bar</p>", "foo bar"),
        ("<p>foo<font><span> </span></font>bar</p>", "foo bar"),
        ("<p>foo <span> </span> bar</p>", "foo bar"),
        ("<p><b>foo</b><span> </span><i>bar</i></p>", "**foo** *bar*"),
        (
            "<p><code><span>let</span><span> </span><span>x</span></code></p>",
            "`let x`",
        ),
        ("<div><p>a</p><span> </span><p>b</p></div>", "a\n\nb"),
        // markdownify drops blank formatting elements and links entirely.
        ("<p>foo<b> </b>bar<a href=\"u\"> </a>baz</p>", "foobarbaz"),
    ] {
        let markdown = convert_html_str(html, &ConversionOptions::default())
            .unwrap()
            .markdown;
        assert_eq!(markdown, expected, "{html}");
    }
}

#[test]
fn html_images_in_headings_and_table_cells_become_alt_text() {
    for (html, expected) in [
        (
            "<h2>Logo <img src=\"h.png\" alt=\"Acme\"></h2>",
            "## Logo Acme",
        ),
        (
            "<table><tr><th><a href=\"/x\"><img src=\"t.png\" alt=\"head\"></a></th></tr>\
             <tr><td><p><img src=\"c.png\" alt=\"a|b\nc\"></p></td></tr></table>",
            "| [head](/x) |\n| --- |\n| a\\|b c |",
        ),
        ("<p><img src=\"p.png\" alt=\"kept\"></p>", "![kept](p.png)"),
    ] {
        let markdown = convert_html_str(html, &ConversionOptions::default())
            .unwrap()
            .markdown;
        assert_eq!(markdown, expected, "{html}");
    }
}

#[test]
fn html_separates_blocks_in_a_blockquote_with_one_blank_line() {
    for (html, expected) in [
        ("<blockquote><p>a</p><p>b</p></blockquote>", "> a\n>\n> b"),
        (
            "<blockquote>\n <div><p>a</p></div>\n <div><p>b</p></div>\n <ul><li>c</li></ul>\n</blockquote>",
            "> a\n>\n> b\n>\n> * c",
        ),
        (
            "<blockquote><blockquote><p>a</p><p>b</p></blockquote><hr><p>c</p></blockquote>",
            "> > a\n> >\n> > b\n>\n> ---\n>\n> c",
        ),
        // Blank lines that belong to the code itself stay.
        (
            "<blockquote><p>a</p><pre>b\n\n\nc</pre></blockquote>",
            "> a\n>\n> ```\n> b\n>\n>\n> c\n> ```",
        ),
    ] {
        let markdown = convert_html_str(html, &ConversionOptions::default())
            .unwrap()
            .markdown;
        assert_eq!(markdown, expected, "{html}");
    }
}

#[test]
fn html_keeps_links_and_images_intact_around_brackets_and_backslashes() {
    let html = concat!(
        r#"<p><a href="https://e.com/a">see ] here</a> <a href="https://e.com/b">[ open</a> "#,
        r#"<a href="https://e.com/c">C:\</a> <a href="https://e.com/d">[1]</a> "#,
        r#"<a href="https://e.com/e"><code>a]b</code></a> <img src="p.png" alt="dir\"></p>"#,
    );
    let markdown = convert_html_str(html, &ConversionOptions::default())
        .unwrap()
        .markdown;
    for expected in [
        r"[see \] here](https://e.com/a)",
        r"[\[ open](https://e.com/b)",
        r"[C:\\](https://e.com/c)",
        "[[1]](https://e.com/d)",
        "[`a]b`](https://e.com/e)",
        r"![dir\\](p.png)",
    ] {
        assert!(
            markdown.contains(expected),
            "missing {expected} in {markdown}"
        );
    }
}

// ---------------------------------------------------------------------------
// PlainTextConverter
// ---------------------------------------------------------------------------

#[test]
fn plain_text_fixtures_match_golden_including_utf16() {
    let md = MarkItFast::new();

    let sample = md.convert_file(fixture_path("text/sample.txt")).unwrap();
    assert_eq!(sample.title, None);
    assert_eq!(sample.markdown, golden_text("text/sample.txt").unwrap());

    let utf16 = md
        .convert_file(fixture_path("text/sample_utf16.txt"))
        .unwrap();
    assert_eq!(utf16.title, None);
    assert_eq!(
        utf16.markdown,
        golden_text("text/sample_utf16.txt").unwrap()
    );

    let empty = md.convert_file(fixture_path("text/empty.txt")).unwrap();
    assert_eq!(empty.markdown, "");
    assert_eq!(PlainTextConverter.priority(), PRIORITY_GENERIC_FILE_FORMAT);
}

#[test]
fn western_text_preserves_accents_and_punctuation_without_a_charset_hint() {
    let md = MarkItFast::new();
    for (bytes, expected) in [
        (&b"Caf\xe9"[..], "Café"),
        (b"Caf\xe9 cr\xe8me", "Café crème"),
        (b"Bl\xe5b\xe6rgr\xf8d \x85 \xc5rhus", "Blåbærgrød … Århus"),
    ] {
        for info in [
            StreamInfo::default(),
            StreamInfo::with_extension("txt"),
            StreamInfo::with_extension("md"),
        ] {
            let detected = markitfast_core::detect(bytes, &info);
            assert_eq!(detected.charset.as_deref(), Some("windows-1252"));
            assert_eq!(md.convert_bytes(bytes, &info).unwrap().markdown, expected);
        }
        assert_eq!(
            markitfast_core::converters::decode_text(bytes, None).unwrap(),
            expected
        );
    }
    let csv = md
        .convert_bytes(
            b"name,city\nJos\xe9,M\xe1laga\n",
            &StreamInfo::with_extension("csv"),
        )
        .unwrap();
    assert!(csv.markdown.contains("| José | Málaga |"));
}

#[test]
fn legacy_detection_handles_late_bytes_and_preserves_japanese_and_binary_detection() {
    let info = StreamInfo::default();
    let mut late = vec![b'a'; 70_000];
    late.extend_from_slice(b" Caf\xe9");
    assert!(
        MarkItFast::new()
            .convert_bytes(&late, &info)
            .unwrap()
            .markdown
            .ends_with(" Café")
    );

    let (japanese, _, _) = encoding_rs::SHIFT_JIS.encode("名前,都市\n佐藤,東京\n");
    let detected = markitfast_core::detect(&japanese, &info);
    assert_eq!(detected.charset.as_deref(), Some("cp932"));
    assert_eq!(
        markitfast_core::converters::decode_text(&japanese, None).unwrap(),
        "名前,都市\n佐藤,東京\n"
    );
    assert_eq!(
        markitfast_core::detect(b"\x80\x01\xff", &info).charset,
        None
    );
}

#[test]
fn plain_text_handles_charsets_late_unicode_and_undecodable_bytes() {
    let md = MarkItFast::new();

    // Explicit charset override (cp1252).
    let latin = b"caf\xE9";
    let cp_info = StreamInfo {
        extension: Some(".txt".into()),
        charset: Some("cp1252".into()),
        ..Default::default()
    };
    let res = md.convert_bytes(latin, &cp_info).unwrap();
    assert_eq!(res.markdown, "caf\u{00E9}");

    // Late non-ASCII UTF-8 beyond 64 KiB sample boundary.
    let mut late = vec![b'a'; 70_000];
    late.extend_from_slice(" café 日本語 😀".as_bytes());
    let late_res = md
        .convert_bytes(&late, &StreamInfo::with_extension("txt"))
        .unwrap();
    assert!(late_res.markdown.ends_with(" café 日本語 😀"));

    // Undecodable bytes with a text extension must never emit the literal word "None".
    let undecodable: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from((7 * i * i + 251 * i + 193) % 256).unwrap())
        .collect();
    for ext in ["txt", "md"] {
        let out = md
            .convert_bytes(&undecodable, &StreamInfo::with_extension(ext))
            .unwrap();
        assert_ne!(out.markdown, "None");
    }

    // Invalid charset hint returns Error::Conversion.
    let bad = StreamInfo {
        extension: Some(".txt".into()),
        charset: Some("definitely-not-a-charset".into()),
        ..Default::default()
    };
    let err = PlainTextConverter
        .convert(b"hello", &bad, &ConversionOptions::default())
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));
}

// ---------------------------------------------------------------------------
// CsvConverter
// ---------------------------------------------------------------------------

#[test]
fn csv_fixtures_match_golden_and_handle_empty_and_malformed() {
    let md = MarkItFast::new();

    assert!(CsvConverter.accepts(&StreamInfo::with_mimetype("application/csv")));

    let people = md.convert_file(fixture_path("people.csv")).unwrap();
    assert_eq!(
        people.markdown.trim_end(),
        golden_text("people.csv").unwrap()
    );

    let sample = md.convert_file(fixture_path("csv/sample.csv")).unwrap();
    assert_eq!(
        sample.markdown.trim_end(),
        golden_text("csv/sample.csv").unwrap()
    );
    assert!(!sample.markdown.contains('\u{FEFF}'));

    let empty = md.convert_file(fixture_path("csv/empty.csv")).unwrap();
    assert_eq!(empty.markdown, "");

    let malformed = md.convert_file(fixture_path("csv/malformed.csv")).unwrap();
    assert!(
        malformed
            .markdown
            .starts_with("| col1 | col2 |\n| --- | --- |\n")
    );
    assert!(malformed.markdown.contains("unterminated quote,123"));
}

#[test]
fn csv_matches_upstream_escaping_blank_rows_separators_and_charsets() {
    let md = MarkItFast::new();

    // Record separators (LF, CRLF, standalone CR) and quoted line breaks.
    for sep in ["\n", "\r\n", "\r"] {
        let csv = format!("name,notes{sep}Alice,\"first{sep}second\"{sep}Bob,plain{sep}");
        let res = md
            .convert_bytes(csv.as_bytes(), &StreamInfo::with_extension("csv"))
            .unwrap();
        assert_eq!(
            res.markdown.trim_end(),
            "| name | notes |\n| --- | --- |\n| Alice | first second |\n| Bob | plain |"
        );
    }

    // Long blank runs (leading, after header, trailing, all) + internal blank row preserved.
    let blank = "\n".repeat(10_000);
    let header = "name,value\n";
    let data = "Alice,1\n\nBob,2,extra\n";
    let expected = "| name | value |  |\n| --- | --- | --- |\n| Alice | 1 |  |\n|  |  |  |\n| Bob | 2 | extra |";
    for input in [
        format!("{blank}{header}{data}"),
        format!("{header}{blank}{data}"),
        format!("{header}{data}{blank}"),
    ] {
        let res = md
            .convert_bytes(input.as_bytes(), &StreamInfo::with_extension("csv"))
            .unwrap();
        assert_eq!(res.markdown.trim_end(), expected);
    }
    let all_blank = md
        .convert_bytes(blank.as_bytes(), &StreamInfo::with_extension("csv"))
        .unwrap();
    assert_eq!(all_blank.markdown, "");

    // Backslashes before pipes vs plain Windows paths + long backslash run.
    let paths = md
        .convert_bytes(
            b"name,path\nWidget,C:\\temp\\file.txt\n",
            &StreamInfo::with_extension("csv"),
        )
        .unwrap();
    assert!(paths.markdown.contains(r"| Widget | C:\temp\file.txt |"));

    let bs = "\\".repeat(4096);
    let long_pipe = format!("{bs}|\n{bs}|\n");
    let long_res = md
        .convert_bytes(long_pipe.as_bytes(), &StreamInfo::with_extension("csv"))
        .unwrap();
    let doubled = format!("{bs}{bs}\\|");
    assert_eq!(
        long_res.markdown.trim_end(),
        format!("| {doubled} |\n| --- |\n| {doubled} |")
    );

    // Explicit CP932 (Shift-JIS) and GB18030 charsets.
    let (cp932_bytes, _, _) = encoding_rs::SHIFT_JIS.encode("名前,都市\n佐藤,東京\n");
    let cp932_info = StreamInfo {
        extension: Some(".csv".into()),
        charset: Some("cp932".into()),
        ..Default::default()
    };
    let cp932_res = md.convert_bytes(&cp932_bytes, &cp932_info).unwrap();
    assert!(cp932_res.markdown.contains("| 名前 | 都市 |"));
    assert!(cp932_res.markdown.contains("| 佐藤 | 東京 |"));

    let (gb_bytes, _, _) = encoding_rs::GB18030.encode("名称,代码\n浦发银行,600000\n");
    let gb_info = StreamInfo {
        extension: Some(".csv".into()),
        charset: Some("gb18030".into()),
        ..Default::default()
    };
    let gb_res = md.convert_bytes(&gb_bytes, &gb_info).unwrap();
    assert!(gb_res.markdown.contains("浦发银行"));

    // Undecodable bytes with .csv never emit `| None |`.
    let undecodable: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from((7 * i * i + 251 * i + 193) % 256).unwrap())
        .collect();
    let bin_res = md
        .convert_bytes(&undecodable, &StreamInfo::with_extension("csv"))
        .unwrap();
    assert_ne!(bin_res.markdown.trim_end(), "| None |\n| --- |");
}

// ---------------------------------------------------------------------------
// JsonConverter
// ---------------------------------------------------------------------------

#[test]
fn json_fixtures_match_golden_and_validate_malformed() {
    let md = MarkItFast::new();

    let sample = md.convert_file(fixture_path("json/sample.json")).unwrap();
    assert_eq!(sample.title, None);
    assert_eq!(sample.markdown, golden_text("json/sample.json").unwrap());

    let empty = md.convert_file(fixture_path("json/empty.json")).unwrap();
    assert_eq!(empty.markdown, "");

    // Direct JsonConverter rejects malformed JSON with Error::Conversion.
    let bad_bytes = std::fs::read(fixture_path("json/malformed.json")).unwrap();
    let err = JsonConverter
        .convert(
            &bad_bytes,
            &StreamInfo::with_extension("json"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));

    // Through MarkItFast, PlainTextConverter fallback preserves raw text matching MarkItDown v0.1.10.
    let fallback = md
        .convert_file(fixture_path("json/malformed.json"))
        .unwrap();
    assert_eq!(
        fallback.markdown,
        golden_text("json/malformed.json").unwrap()
    );

    // JSONL valid vs malformed.
    let valid_jsonl = b"{\"a\": 1}\n{\"b\": \"caf\xC3\xA9\"}\n";
    let jsonl_res = md
        .convert_bytes(valid_jsonl, &StreamInfo::with_extension("jsonl"))
        .unwrap();
    assert_eq!(jsonl_res.markdown, "{\"a\": 1}\n{\"b\": \"café\"}\n");

    let bad_jsonl = JsonConverter
        .convert(
            b"{\"ok\": 1}\n{broken}\n",
            &StreamInfo::with_extension("jsonl"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(bad_jsonl, Error::Conversion(_)));

    // Never intercepts Jupyter notebooks.
    assert!(!JsonConverter.accepts(&StreamInfo::with_extension("ipynb")));
    assert!(!JsonConverter.accepts(&StreamInfo::with_mimetype("application/x-ipynb+json")));
}

// ---------------------------------------------------------------------------
// XmlConverter
// ---------------------------------------------------------------------------

#[test]
fn xml_fixtures_match_golden_and_validate_malformed() {
    let md = MarkItFast::new();

    let sample = md.convert_file(fixture_path("xml/sample.xml")).unwrap();
    assert_eq!(sample.title, None);
    assert_eq!(sample.markdown, golden_text("xml/sample.xml").unwrap());

    let empty = md.convert_file(fixture_path("xml/empty.xml")).unwrap();
    assert_eq!(empty.markdown, "");

    // Direct XmlConverter rejects malformed XML with Error::Conversion.
    let bad_bytes = std::fs::read(fixture_path("xml/malformed.xml")).unwrap();
    let err = XmlConverter
        .convert(
            &bad_bytes,
            &StreamInfo::with_extension("xml"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));

    // Through MarkItFast, PlainTextConverter fallback matches MarkItDown v0.1.10.
    let fallback = md.convert_file(fixture_path("xml/malformed.xml")).unwrap();
    assert_eq!(fallback.markdown, golden_text("xml/malformed.xml").unwrap());

    // XmlConverter declines RSS and Atom feeds even when extension is `.xml`.
    let rss_bytes = std::fs::read(fixture_path("rss/sample_rss.xml")).unwrap();
    let atom_bytes = std::fs::read(fixture_path("rss/sample_atom.xml")).unwrap();
    assert!(!XmlConverter.accepts_bytes(&rss_bytes, &StreamInfo::with_extension("xml")));
    assert!(!XmlConverter.accepts_bytes(&atom_bytes, &StreamInfo::with_extension("xml")));
}

// ---------------------------------------------------------------------------
// RssConverter
// ---------------------------------------------------------------------------

#[test]
fn rss_and_atom_fixtures_match_golden_byte_for_byte() {
    let md = MarkItFast::new();

    let rss = md.convert_file(fixture_path("rss/sample_rss.xml")).unwrap();
    assert_eq!(rss.title.as_deref(), Some("MarkItFast Engineering Feed"));
    assert_eq!(rss.markdown, golden_text("rss/sample_rss.xml").unwrap());

    let atom = md
        .convert_file(fixture_path("rss/sample_atom.xml"))
        .unwrap();
    assert_eq!(atom.title.as_deref(), Some("MarkItFast Releases"));
    assert_eq!(atom.markdown, golden_text("rss/sample_atom.xml").unwrap());

    // Empty feed returns empty string cleanly.
    let empty = RssConverter
        .convert(
            b"",
            &StreamInfo::with_extension("rss"),
            &ConversionOptions::default(),
        )
        .unwrap();
    assert_eq!(empty.markdown, "");

    // Malformed RSS returns Error::Conversion directly.
    let bad_bytes = std::fs::read(fixture_path("rss/malformed.rss")).unwrap();
    let err = RssConverter
        .convert(
            &bad_bytes,
            &StreamInfo::with_extension("rss"),
            &ConversionOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Conversion(_)));
}

#[test]
fn rss_and_atom_untitled_entries_keep_the_date_off_the_previous_body() {
    let md = MarkItFast::new();

    // Microblog feeds (Mastodon, for one) publish items without a `<title>`.
    let rss = br#"<rss><channel><title>Feed</title>
      <item><pubDate>Monday</pubDate><description>&lt;p&gt;First.&lt;/p&gt;</description></item>
      <item><pubDate>Tuesday</pubDate><description>Second.</description></item>
    </channel></rss>"#;
    let res = md
        .convert_bytes(rss, &StreamInfo::with_extension("rss"))
        .unwrap();
    assert_eq!(
        res.markdown,
        "# Feed\nPublished on: Monday\nFirst.\n\nPublished on: Tuesday\nSecond."
    );

    let atom = br#"<feed xmlns="http://www.w3.org/2005/Atom">
      <entry><content>First.</content></entry>
      <entry><updated>Tuesday</updated><content>Second.</content></entry>
    </feed>"#;
    let res = md
        .convert_bytes(atom, &StreamInfo::with_extension("atom"))
        .unwrap();
    assert_eq!(res.markdown, "First.\n\nUpdated on: Tuesday\nSecond.");
}

#[test]
fn rss_and_atom_cover_upstream_namespaces_xml_base_and_edge_cases() {
    let md = MarkItFast::new();

    // 1. Atom namespace prefixes + ignoring foreign namespace elements.
    let ns_atom = br#"<a:feed xmlns:a="http://www.w3.org/2005/Atom" xmlns="urn:example:other">
  <title>Unrelated title</title>
  <a:title>Example feed</a:title>
  <entry><title>Unrelated entry</title><content>Unrelated content.</content></entry>
  <a:entry>
    <a:title>Example entry</a:title>
    <content>Unrelated content.</content>
    <a:content>Entry content.</a:content>
  </a:entry>
</a:feed>"#;
    let res = md
        .convert_bytes(ns_atom, &StreamInfo::with_extension("xml"))
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("Example feed"));
    assert!(res.markdown.contains("## Example entry"));
    assert!(res.markdown.contains("Entry content."));
    assert!(!res.markdown.contains("Unrelated"));

    // 2. RSS content namespace alias (`xmlns:c=...`) & ignoring nested extension/image metadata.
    let ns_rss = br#"<rss xmlns:c="http://purl.org/rss/1.0/modules/content/">
      <channel>
        <image><title>Wrong feed title</title></image>
        <title>Feed</title>
        <item>
          <title>Entry</title>
          <extension><description>Wrong body.</description></extension>
          <c:encoded>Before <b>nested</b> <![CDATA[after.]]></c:encoded>
        </item>
      </channel>
    </rss>"#;
    let rss_res = md
        .convert_bytes(ns_rss, &StreamInfo::with_extension("rss"))
        .unwrap();
    assert_eq!(rss_res.title.as_deref(), Some("Feed"));
    assert_eq!(
        rss_res.markdown,
        "# Feed\n\n## Entry\nBefore **nested** after."
    );
    assert!(!rss_res.markdown.contains("Wrong"));

    // 3. RSS 1.0 (`rdf:RDF`).
    let rdf_rss = br#"<?xml version="1.0"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/">
  <channel><title>RDF Feed</title><description>RDF Desc</description></channel>
  <item><title>RDF Item</title><description>Item &lt;em&gt;body&lt;/em&gt;.</description></item>
</rdf:RDF>"#;
    let rdf_res = md
        .convert_bytes(rdf_rss, &StreamInfo::with_extension("xml"))
        .unwrap();
    assert_eq!(rdf_res.title.as_deref(), Some("RDF Feed"));
    assert!(rdf_res.markdown.contains("## RDF Item"));
    assert!(rdf_res.markdown.contains("Item *body*."));

    // 4. Atom relative URL resolution against stream_info.url & empty xml:base inheritance.
    let base_atom = br#"<feed xmlns="http://www.w3.org/2005/Atom" xml:base="../stories/">
      <entry xml:base="2026/">
        <content type="html" xml:base="">
          <![CDATA[<a href="story">Read</a> <a href="http://[invalid">Bad</a> <a href="javascript:alert(1)">JS</a>]]>
        </content>
      </entry>
    </feed>"#;
    let mut base_info = StreamInfo::with_url("https://example.com/news/feed.xml");
    base_info.extension = Some(".atom".into());
    let base_res = md.convert_bytes(base_atom, &base_info).unwrap();
    assert_eq!(
        base_res.markdown,
        "[Read](https://example.com/stories/2026/story) Bad JS"
    );

    // 5. Atom binary content skipped; plain text dedented without HTML parsing.
    let binary_and_text = br#"<feed xmlns="http://www.w3.org/2005/Atom">
      <title>Feed</title>
      <entry>
        <title>Entry</title>
        <summary type="text/plain">Use &lt;job_id&gt;.</summary>
        <content type="application/octet-stream">iVBORw0KGgo=</content>
      </entry>
    </feed>"#;
    let bt_res = md
        .convert_bytes(binary_and_text, &StreamInfo::with_extension("atom"))
        .unwrap();
    assert!(bt_res.markdown.contains("Use <job_id>."));
    assert!(!bt_res.markdown.contains("iVBORw0KGgo"));
}

// ---------------------------------------------------------------------------
// HtmlConverter & exported html helpers
// ---------------------------------------------------------------------------

#[test]
fn html_fixtures_match_golden_and_handle_empty_and_malformed() {
    let md = MarkItFast::new();

    let sample = md.convert_file(fixture_path("html/sample.html")).unwrap();
    assert_eq!(sample.title.as_deref(), Some("MarkItFast HTML Fixture"));
    assert_eq!(sample.markdown, golden_text("html/sample.html").unwrap());

    let empty = md.convert_file(fixture_path("html/empty.html")).unwrap();
    assert_eq!(empty.title, None);
    assert_eq!(empty.markdown, "");

    let malformed = md
        .convert_file(fixture_path("html/malformed.html"))
        .unwrap();
    assert!(malformed.markdown.contains("Unclosed"));
    assert!(malformed.markdown.contains("Paragraph"));
    assert!(malformed.markdown.contains("bold"));
    assert!(malformed.markdown.contains("orphan"));

    assert_eq!(HtmlConverter.priority(), PRIORITY_GENERIC_FILE_FORMAT);
}

#[test]
fn html_exported_helpers_and_upstream_edge_cases() {
    let opts = ConversionOptions::default();

    // Direct convert_html_str & convert_html_fragment calls (reused by epub/msg/services).
    let doc = convert_html_str(
        "<html><head><title>Doc</title></head><body><h1>Hi</h1><p>Body</p></body></html>",
        &opts,
    )
    .unwrap();
    assert_eq!(doc.title.as_deref(), Some("Doc"));
    assert_eq!(doc.markdown, "# Hi\n\nBody");

    let frag = convert_html_fragment(
        "<ul><li>One<ul><li>Sub</li></ul></li></ul><ol start=\"5\"><li>Five</li></ol>",
        &opts,
    )
    .unwrap();
    assert_eq!(frag, "* One\n  + Sub\n\n5. Five");

    // Non-UTF-8 percent-encoded URLs, %2F, literal %, and unquoted query/fragment.
    let links_html = concat!(
        r#"<a href="https://abc.com/hist/%a5%c8%a5%c3">sjis</a> "#,
        r#"<a href="https://example.com/a path/日本語">uni</a> "#,
        r#"<a href="https://example.com/items/a%2Fb">slash</a> "#,
        r#"<a href="https://example.com/a path?q=a b#frag space">qf</a>"#,
    );
    let links_md = convert_html_fragment(links_html, &opts).unwrap();
    assert!(links_md.contains("[sjis](https://abc.com/hist/%a5%c8%a5%c3)"));
    assert!(links_md.contains("[uni](https://example.com/a%20path/%E6%97%A5%E6%9C%AC%E8%AA%9E)"));
    assert!(links_md.contains("[slash](https://example.com/items/a%2Fb)"));
    assert!(links_md.contains("[qf](https://example.com/a%20path?q=a b#frag space)"));

    // Table without <th> emits empty header row; hostile colspan is safely capped.
    let tbl_md = convert_html_fragment(
        "<table><caption>Cap</caption><tr><td>A</td><td colspan=\"999999\">B</td></tr></table>",
        &opts,
    )
    .unwrap();
    assert!(tbl_md.starts_with("Cap\n\n|  |"));
    assert!(tbl_md.contains("| A | B |"));

    // keep_data_uris toggle through MarkItFast options.
    let img_html = b"<img alt=\"dot\" src=\"DATA:image/png;base64,AAAA\">";
    let truncated = MarkItFast::new()
        .convert_bytes(img_html, &StreamInfo::with_extension("html"))
        .unwrap();
    assert_eq!(truncated.markdown, "![dot](DATA:image/png;base64...)");

    let kept = MarkItFast::with_options(ConversionOptions::default().with_keep_data_uris(true))
        .convert_bytes(img_html, &StreamInfo::with_extension("html"))
        .unwrap();
    assert_eq!(kept.markdown, "![dot](DATA:image/png;base64,AAAA)");

    // Links inside <pre> render as plain text.
    let pre_md = convert_html_fragment(
        "<pre>See <a href=\"https://example.com\">here</a></pre>",
        &opts,
    )
    .unwrap();
    assert_eq!(pre_md, "```\nSee here\n```");
}

#[test]
fn html_line_breaks_inside_pre_keep_code_lines_apart() {
    let opts = ConversionOptions::default();
    let md = convert_html_fragment(
        "<pre><code>let a = 1;<br><span>let b = 2;<br/></span>let c = 3;<br></code></pre>",
        &opts,
    )
    .unwrap();
    assert_eq!(md, "```\nlet a = 1;\nlet b = 2;\nlet c = 3;\n```");
}

// ---------------------------------------------------------------------------
// WikipediaConverter
// ---------------------------------------------------------------------------

#[test]
fn wikipedia_fixture_matches_golden_and_gates_on_url() {
    let md = MarkItFast::new();
    let bytes = std::fs::read(fixture_path("html/wikipedia.html")).unwrap();

    // With Wikipedia URL -> WikipediaConverter extracts article title & #mw-content-text.
    let mut wiki_info =
        StreamInfo::with_url("https://en.wikipedia.org/wiki/Rust_(programming_language)");
    wiki_info.extension = Some(".html".into());
    let wiki_res = md.convert_bytes(&bytes, &wiki_info).unwrap();
    assert_eq!(
        wiki_res.title.as_deref(),
        Some("Rust (programming language)")
    );
    assert_eq!(
        wiki_res.markdown.trim(),
        golden_text("html/wikipedia.html").unwrap().trim()
    );
    assert!(!wiki_res.markdown.contains("Navigation sidebar noise"));

    // Without Wikipedia URL -> generic HtmlConverter runs (keeps sidebar & <title>).
    let generic_res = md
        .convert_bytes(&bytes, &StreamInfo::with_extension("html"))
        .unwrap();
    assert_eq!(
        generic_res.title.as_deref(),
        Some("Rust (programming language) - Wikipedia")
    );
    assert!(generic_res.markdown.contains("Navigation sidebar noise"));

    // Italicized & mixed markup titles, missing title, blank title, mobile URL.
    let italic_page = br#"<html><head><title>Titanic (1997 film) - Wikipedia</title></head><body>
      <h1 id="firstHeading"><i>Titanic</i> (1997 film)</h1>
      <div id="mw-content-text"><p>Film body.</p></div>
    </body></html>"#;
    let mut mobile_info = StreamInfo::with_url("https://en.m.wikipedia.org/wiki/Titanic");
    mobile_info.mimetype = Some("text/html".into());
    let mobile_res = md.convert_bytes(italic_page, &mobile_info).unwrap();
    assert_eq!(mobile_res.title.as_deref(), Some("Titanic (1997 film)"));
    assert_eq!(mobile_res.markdown, "# Titanic (1997 film)\n\nFilm body.");

    let blank_title = b"<html><head><title>   </title></head><body><div id='mw-content-text'><p>Hello</p></div></body></html>";
    let blank_res = WikipediaConverter
        .convert(blank_title, &mobile_info, &ConversionOptions::default())
        .unwrap();
    assert_eq!(blank_res.title, None);
    assert_eq!(blank_res.markdown, "Hello");
    assert!(!blank_res.markdown.contains('#'));
}

// ---------------------------------------------------------------------------
// Limits & timeouts across web/structured converters
// ---------------------------------------------------------------------------

#[test]
fn respects_input_size_and_timeout_limits() {
    let small_opts = ConversionOptions {
        max_input_bytes: 16,
        ..Default::default()
    };
    let md_small = MarkItFast::with_options(small_opts);
    for (ext, payload) in [
        (
            "html",
            b"<html><body><p>More than 16 bytes</p></body></html>".as_slice(),
        ),
        ("json", b"{\"message\": \"more than 16 bytes\"}".as_slice()),
        (
            "xml",
            b"<root><item>more than 16 bytes</item></root>".as_slice(),
        ),
        ("csv", b"col1,col2\nvalue1,value2\n".as_slice()),
    ] {
        let err = md_small
            .convert_bytes(payload, &StreamInfo::with_extension(ext))
            .unwrap_err();
        assert!(matches!(err, Error::InputTooLarge { limit: 16 }));
    }

    let md_timeout =
        MarkItFast::with_options(ConversionOptions::default().with_timeout(Duration::ZERO));
    let err = md_timeout
        .convert_bytes(b"<p>hi</p>", &StreamInfo::with_extension("html"))
        .unwrap_err();
    assert!(matches!(err, Error::Timeout { .. }));
}

#[test]
fn unhinted_japanese_csv_and_inline_whitespace() {
    let (encoded, _, _) =
        encoding_rs::SHIFT_JIS.encode("名前,都市,年齢\n佐藤,東京,30\n髙橋,大阪,29\n");
    let md = MarkItFast::new();
    for info in [StreamInfo::default(), StreamInfo::with_extension(".csv")] {
        let result = md.convert_bytes(&encoded, &info).unwrap();
        assert!(result.markdown.contains("| 髙橋 | 大阪 |"));
    }
    let info = StreamInfo {
        url: Some("https://www.bing.com/search?q=example".into()),
        ..StreamInfo::with_extension(".html")
    };
    let result = md
        .convert_bytes(
            b"<li class='b_algo'>One<strong> two</strong> three</li>",
            &info,
        )
        .unwrap();
    assert!(result.markdown.contains("One **two** three"));
}

#[test]
fn xml_declared_encoding_decodes_non_utf8_feeds_and_documents() {
    let md = MarkItFast::new();
    // "Привет" in windows-1251.
    let cyrillic: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2";
    let feed = |declaration: &str, title: &[u8]| {
        [
            declaration.as_bytes(),
            b"<rss version=\"2.0\"><channel><title>",
            title,
            b"</title></channel></rss>",
        ]
        .concat()
    };
    let rss = StreamInfo::with_extension("rss");
    let declared = "<?xml version=\"1.0\" encoding=\"windows-1251\"?>";

    for info in [&rss, &StreamInfo::default()] {
        let res = md.convert_bytes(&feed(declared, cyrillic), info).unwrap();
        assert_eq!(res.title.as_deref(), Some("Привет"), "{info:?}");
    }

    let document = [
        b"<?xml version='1.0' encoding = 'KOI8-R' ?><a>".as_slice(),
        b"\xf0\xd2\xc9\xd7\xc5\xd4</a>",
    ]
    .concat();
    let res = md
        .convert_bytes(&document, &StreamInfo::with_extension("xml"))
        .unwrap();
    assert!(res.markdown.ends_with("<a>Привет</a>"), "{}", res.markdown);

    // A caller's charset still wins over the declaration.
    let hinted = StreamInfo {
        charset: Some("windows-1252".into()),
        ..rss.clone()
    };
    let res = md
        .convert_bytes(&feed(declared, cyrillic), &hinted)
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("Ïðèâåò"));

    // Declarations that the bytes contradict, or that name nothing usable,
    // keep the usual Western fallback.
    for label in ["UTF-8", "UTF-16", "no-such-encoding"] {
        let declaration = format!("<?xml version=\"1.0\" encoding=\"{label}\"?>");
        let res = md
            .convert_bytes(&feed(&declaration, b"caf\xe9"), &rss)
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("café"), "{label}");
    }
}

fn ragged_table(size: usize) -> String {
    format!(
        "<table><tr>{}</tr>{}</table>",
        "<td>".repeat(size),
        "<tr><td>".repeat(size)
    )
}

#[test]
fn html_colspan_cells_count_toward_the_padding_budget() {
    // One row is never ragged, yet these spans expand to over 8M empty cells.
    let html = format!(
        "<table><tr>{}</tr></table>",
        "<td colspan=64>".repeat(140_000)
    );
    let result =
        MarkItFast::new().convert_bytes(html.as_bytes(), &StreamInfo::with_extension(".html"));
    assert!(matches!(
        result,
        Err(Error::TablePaddingLimitExceeded { .. })
    ));
}

#[test]
fn ragged_html_tables_share_one_padding_budget() {
    let md = MarkItFast::new();
    let html = StreamInfo::with_extension(".html");
    let is_limited = |result: markitfast_core::Result<_>| {
        matches!(result, Err(Error::TablePaddingLimitExceeded { .. }))
    };

    assert!(is_limited(
        md.convert_bytes(ragged_table(4_000).as_bytes(), &html)
    ));

    // Each table fits on its own, but not all of them together.
    let table = ragged_table(1_500);
    assert!(md.convert_bytes(table.as_bytes(), &html).is_ok());
    assert!(is_limited(
        md.convert_bytes(table.repeat(5).as_bytes(), &html)
    ));

    // Feed items are separate fragments of the same conversion.
    let item =
        format!("<item><title>t</title><description><![CDATA[{table}]]></description></item>");
    let feed = format!(
        "<rss version=\"2.0\"><channel><title>f</title>{}</channel></rss>",
        item.repeat(5)
    );
    assert!(is_limited(md.convert_bytes(
        feed.as_bytes(),
        &StreamInfo::with_extension(".rss")
    )));
}
