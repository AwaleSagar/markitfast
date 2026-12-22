//! Integration tests for converting whole inputs through `MarkItFast`.

use markitfast_core::{MarkItFast, StreamInfo};

#[test]
fn csv_becomes_markdown_table() {
    let md = MarkItFast::new();
    let out = md
        .convert_bytes(
            b"Name,Age\nAlice,30\nBob,25\n",
            &StreamInfo::with_extension("csv"),
        )
        .unwrap();
    assert_eq!(
        out.markdown,
        "| Name | Age |\n| --- | --- |\n| Alice | 30 |\n| Bob | 25 |"
    );
}

#[test]
fn csv_strips_all_leading_boms_but_preserves_cell_content() {
    let md = MarkItFast::new();
    for value in ["plain", "with,comma"] {
        let csv = format!("\u{feff}\u{feff}\u{feff}name,notes\nAda,\"\u{feff}{value}\"");
        let out = md
            .convert_bytes(csv.as_bytes(), &StreamInfo::with_extension("csv"))
            .unwrap();
        assert_eq!(
            out.markdown,
            format!("| name | notes |\n| --- | --- |\n| Ada | \u{feff}{value} |")
        );
    }
}

#[test]
fn csv_escapes_pipes() {
    let md = MarkItFast::new();
    let out = md
        .convert_bytes(b"a\nx|y\n", &StreamInfo::with_extension("csv"))
        .unwrap();
    assert!(out.markdown.contains("x\\|y"));
}

#[test]
fn plain_text_passes_through() {
    let md = MarkItFast::new();
    let out = md
        .convert_bytes(b"hello world", &StreamInfo::default())
        .unwrap();
    assert_eq!(out.markdown, "hello world");
}

#[test]
fn unsupported_format_is_an_error() {
    let md = MarkItFast::new();
    assert!(
        md.convert_bytes(b"%PDF-1.7", &StreamInfo::default())
            .is_err()
    );
}

#[test]
fn fixture_file_converts() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/people.csv"
    );
    let out = MarkItFast::new().convert_file(path).unwrap();
    assert!(out.markdown.starts_with("| name | city |"));
}
