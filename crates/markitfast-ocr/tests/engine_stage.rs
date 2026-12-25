//! Integration and unit tests for the end-to-end OCR [`Engine`] and Markdown assembly.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use markitfast_ocr::decode::DecodeLimits;
use markitfast_ocr::engine::{Engine, Options};
use markitfast_ocr::error::Error;
use markitfast_ocr::layout::{Block, BlockKind};
use markitfast_ocr::markdown::{MarkdownOptions, page_markdown, render_html_table_markdown};
use markitfast_ocr::raster::Gray;
use markitfast_ocr::recognize::RecognizedLine;
use markitfast_ocr::tables::{TableCell, TableResult};

fn make_line(text: &str, box_coords: [f32; 4]) -> RecognizedLine {
    RecognizedLine {
        box_coords,
        text: text.to_string(),
        conf: 0.99,
        tokens: Vec::new(),
    }
}

#[test]
fn blank_image_returns_empty_markdown() {
    let engine = Engine::new(Options {
        threads: Some(2),
        ..Options::default()
    })
    .unwrap();
    let white = Gray::new(400, 500, vec![255u8; 400 * 500]).unwrap();
    let page = engine.recognize_gray(&white, None).unwrap();
    assert!(page.lines.is_empty(), "blank page must have 0 lines");
    assert!(page.blocks.is_empty(), "blank page must have 0 blocks");
    assert!(page.tables.is_empty(), "blank page must have 0 tables");
    assert_eq!(page.markdown, "", "blank page must emit empty markdown");
}

#[test]
fn cancel_callback_fires_cleanly() {
    let engine = Engine::new(Options {
        threads: Some(2),
        ..Options::default()
    })
    .unwrap();
    let white = Gray::new(128, 128, vec![255u8; 128 * 128]).unwrap();

    // Immediate cancellation on recognize_gray
    let mut always_cancel = || true;
    let err = engine
        .recognize_gray(&white, Some(&mut always_cancel))
        .unwrap_err();
    assert!(
        matches!(err, Error::Cancelled),
        "expected Cancelled, got {err:?}"
    );

    // Immediate cancellation on convenience decoders
    let raw_gray = vec![255u8; 16];
    let err = engine
        .recognize_raw_gray(&raw_gray, 4, 4, false, Some(&mut always_cancel))
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));

    let raw_rgb = vec![255u8; 16 * 3];
    let err = engine
        .recognize_raw_rgb(&raw_rgb, 4, 4, Some(&mut always_cancel))
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));

    let err = engine
        .recognize_jpeg(&[0xFF, 0xD8], Some(&mut always_cancel))
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));

    let err = engine
        .recognize_ccitt_fax(&[0x00], 8, 1, -1, false, Some(&mut always_cancel))
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));

    // Mid-pipeline cancellation (fires on second poll)
    let mut polls = 0usize;
    let mut cancel_after_one = || {
        polls += 1;
        polls >= 2
    };
    let err = engine
        .recognize_gray(&white, Some(&mut cancel_after_one))
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
    assert!(polls >= 2);
}

#[test]
fn tiny_1x1_image_does_not_panic() {
    let engine = Engine::new(Options {
        threads: Some(2),
        orient: false,
        deskew: false,
        ..Options::default()
    })
    .unwrap();

    let white_1x1 = Gray::new(1, 1, vec![255u8]).unwrap();
    let p1 = engine.recognize_gray(&white_1x1, None).unwrap();
    assert!(p1.markdown.is_empty());

    let black_1x1 = Gray::new(1, 1, vec![0u8]).unwrap();
    let p2 = engine.recognize_gray(&black_1x1, None).unwrap();
    assert!(p2.markdown.is_empty());

    // Convenience raw gray & RGB on 2x2 white
    let p3 = engine
        .recognize_raw_gray(&[255u8; 4], 2, 2, false, None)
        .unwrap();
    assert!(p3.markdown.is_empty());

    let p4 = engine.recognize_raw_rgb(&[255u8; 12], 2, 2, None).unwrap();
    assert!(p4.markdown.is_empty());
}

/// Pages no scanner should produce must still give a result, never a panic.
#[test]
fn hostile_pages_are_read_without_errors() {
    let engine = Engine::new(Options {
        threads: Some(2),
        ..Options::default()
    })
    .unwrap();
    let noise = |x: usize, y: usize| {
        let mixed = (x * 7919 + y * 104_729) ^ (x * y);
        u8::try_from(mixed % 256).unwrap()
    };
    type Pattern<'a> = &'a dyn Fn(usize, usize) -> u8;
    let pages: [(&str, usize, usize, Pattern<'_>); 7] = [
        ("all black", 600, 800, &|_, _| 0),
        ("noise", 500, 500, &noise),
        ("checkerboard", 400, 400, &|x, y| {
            if (x + y) % 2 == 0 { 0 } else { 255 }
        }),
        ("one row", 3000, 1, &|x, _| if x % 9 < 4 { 0 } else { 255 }),
        ("one column", 1, 3000, &|_, y| {
            if y % 9 < 4 { 0 } else { 255 }
        }),
        ("very wide", 8000, 40, &|x, y| {
            if x % 20 < 8 && y > 9 { 0 } else { 255 }
        }),
        ("ruled grid", 700, 700, &|x, y| {
            if x % 50 < 2 || y % 50 < 2 { 0 } else { 255 }
        }),
    ];
    for (name, width, height, pattern) in pages {
        let pixels = (0..height)
            .flat_map(|y| (0..width).map(move |x| pattern(x, y)))
            .collect();
        let page = Gray::new(width, height, pixels).unwrap();
        let read = engine.recognize_gray(&page, None);
        assert!(read.is_ok(), "{name}: {:?}", read.err());
        if name == "all black" {
            assert_eq!(read.unwrap().markdown, "", "{name}");
        }
    }
}

#[test]
fn decode_limits_enforced_before_ocr() {
    let engine = Engine::new(Options {
        threads: Some(1),
        decode_limits: DecodeLimits {
            max_dimension: 16,
            max_pixels: 256,
            max_bytes: 1024,
        },
        ..Options::default()
    })
    .unwrap();

    let big = Gray::new(32, 32, vec![255u8; 32 * 32]).unwrap();
    let err = engine.recognize_gray(&big, None).unwrap_err();
    assert!(matches!(err, Error::LimitExceeded { .. }));

    let err = engine
        .recognize_raw_gray(&vec![255u8; 32 * 32], 32, 32, false, None)
        .unwrap_err();
    assert!(matches!(err, Error::LimitExceeded { .. }));
}

#[test]
fn markdown_formatting_headings_lists_furniture_and_tables() {
    let lines = vec![
        make_line("Running Header", [10.0, 5.0, 200.0, 20.0]),
        make_line("Introduction", [10.0, 30.0, 180.0, 50.0]),
        make_line("This is a hyphen-", [10.0, 60.0, 200.0, 75.0]),
        make_line("ated paragraph.", [10.0, 78.0, 180.0, 93.0]),
        make_line("• First item", [10.0, 100.0, 150.0, 115.0]),
        make_line("continues here", [20.0, 118.0, 160.0, 133.0]),
        make_line("• Second item", [10.0, 136.0, 150.0, 151.0]),
        make_line("Page 1", [10.0, 500.0, 80.0, 515.0]),
    ];

    let blocks = vec![
        Block {
            kind: BlockKind::PageHeader,
            bbox: [10.0, 5.0, 200.0, 20.0],
            line_indices: vec![0],
            text: "Running Header".to_string(),
        },
        Block {
            kind: BlockKind::SectionHeader,
            bbox: [10.0, 30.0, 180.0, 50.0],
            line_indices: vec![1],
            text: "Introduction".to_string(),
        },
        Block {
            kind: BlockKind::Text,
            bbox: [10.0, 60.0, 200.0, 93.0],
            line_indices: vec![2, 3],
            text: "This is a hyphen-\nated paragraph.".to_string(),
        },
        Block {
            kind: BlockKind::ListGroup,
            bbox: [10.0, 100.0, 160.0, 151.0],
            line_indices: vec![4, 5, 6],
            text: "• First item\ncontinues here\n• Second item".to_string(),
        },
        Block {
            kind: BlockKind::Table,
            bbox: [10.0, 170.0, 300.0, 240.0],
            line_indices: vec![],
            text: String::new(),
        },
        Block {
            kind: BlockKind::Table,
            bbox: [10.0, 260.0, 300.0, 340.0],
            line_indices: vec![],
            text: String::new(),
        },
        Block {
            kind: BlockKind::Picture,
            bbox: [10.0, 360.0, 200.0, 460.0],
            line_indices: vec![],
            text: String::new(),
        },
        Block {
            kind: BlockKind::PageFooter,
            bbox: [10.0, 500.0, 80.0, 515.0],
            line_indices: vec![7],
            text: "Page 1".to_string(),
        },
    ];

    let simple_table = TableResult {
        num_rows: 2,
        num_cols: 2,
        num_header_rows: 1,
        cells: vec![
            TableCell {
                row: 0,
                col: 0,
                rowspan: 1,
                colspan: 1,
                is_header: true,
                text: "Metric".to_string(),
                word_indices: vec![],
            },
            TableCell {
                row: 0,
                col: 1,
                rowspan: 1,
                colspan: 1,
                is_header: true,
                text: "Score".to_string(),
                word_indices: vec![],
            },
            TableCell {
                row: 1,
                col: 0,
                rowspan: 1,
                colspan: 1,
                is_header: false,
                text: "WER".to_string(),
                word_indices: vec![],
            },
            TableCell {
                row: 1,
                col: 1,
                rowspan: 1,
                colspan: 1,
                is_header: false,
                text: "3.2%".to_string(),
                word_indices: vec![],
            },
        ],
        outside_text: String::new(),
        html: "<table>\n<tr><th>Metric</th><th>Score</th></tr>\n<tr><td>WER</td><td>3.2%</td></tr>\n</table>"
            .to_string(),
    };

    let merged_table = TableResult {
        num_rows: 2,
        num_cols: 2,
        num_header_rows: 1,
        cells: vec![
            TableCell {
                row: 0,
                col: 0,
                rowspan: 1,
                colspan: 2,
                is_header: true,
                text: "Summary".to_string(),
                word_indices: vec![],
            },
            TableCell {
                row: 1,
                col: 0,
                rowspan: 1,
                colspan: 1,
                is_header: false,
                text: "A".to_string(),
                word_indices: vec![],
            },
            TableCell {
                row: 1,
                col: 1,
                rowspan: 1,
                colspan: 1,
                is_header: false,
                text: "B".to_string(),
                word_indices: vec![],
            },
        ],
        outside_text: String::new(),
        html: "<table>\n<tr><th colspan=\"2\">Summary</th></tr>\n<tr><td>A</td><td>B</td></tr>\n</table>"
            .to_string(),
    };

    let mut tables = BTreeMap::new();
    tables.insert(4, simple_table);
    tables.insert(5, merged_table.clone());

    let md_with_furniture = page_markdown(
        &lines,
        &blocks,
        &tables,
        &MarkdownOptions { furniture: true },
    );
    assert_eq!(
        md_with_furniture,
        [
            "Running Header",
            "## Introduction",
            "This is a hyphenated paragraph.",
            "• First item continues here\n• Second item",
            "| Metric | Score |\n| ---- | ---- |\n| WER | 3.2% |",
            merged_table.html.as_str(),
            "![](picture-0)",
            "Page 1",
        ]
        .join("\n\n")
    );

    let md_no_furniture = page_markdown(
        &lines,
        &blocks,
        &tables,
        &MarkdownOptions { furniture: false },
    );
    assert!(!md_no_furniture.contains("Running Header"));
    assert!(!md_no_furniture.contains("Page 1"));
    assert!(md_no_furniture.starts_with("## Introduction"));

    // Verify HTML-to-pipe helper for geometric fallback tables
    let simple_html =
        "<table>\n<tr><th>X</th><th>Y</th></tr>\n<tr><td>1</td><td>2</td></tr>\n</table>";
    assert_eq!(
        render_html_table_markdown(simple_html),
        "| X | Y |\n| ---- | ---- |\n| 1 | 2 |"
    );
    let spanned_html =
        "<table>\n<tr><th rowspan=\"2\">X</th><th>Y</th></tr>\n<tr><td>2</td></tr>\n</table>";
    assert_eq!(render_html_table_markdown(spanned_html), spanned_html);
}

fn load_pngs_gray(paths: &[PathBuf]) -> Result<Vec<Gray>, Box<dyn std::error::Error>> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("workspace root not found")?
        .to_path_buf();
    let venv_py = repo_root.join("tmp/ocr-ref/indra/venv/bin/python");
    let python = if venv_py.exists() {
        venv_py
    } else {
        PathBuf::from("python3")
    };

    let script = r#"
import struct, sys, cv2
out = sys.stdout.buffer
for p in sys.argv[1:]:
    img = cv2.imread(p, cv2.IMREAD_GRAYSCALE)
    if img is None:
        raise RuntimeError(f"failed to read {p}")
    h, w = img.shape[:2]
    out.write(struct.pack("<II", w, h))
    out.write(img.tobytes())
out.flush()
"#;

    let output = Command::new(&python)
        .arg("-c")
        .arg(script)
        .args(paths)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "python PNG decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let buf = output.stdout;
    let mut pos = 0usize;
    let mut images = Vec::with_capacity(paths.len());
    for _ in paths {
        let w_bytes: [u8; 4] = buf
            .get(pos..pos + 4)
            .ok_or("truncated PNG width header")?
            .try_into()?;
        let h_bytes: [u8; 4] = buf
            .get(pos + 4..pos + 8)
            .ok_or("truncated PNG height header")?
            .try_into()?;
        let w = usize::try_from(u32::from_le_bytes(w_bytes))?;
        let h = usize::try_from(u32::from_le_bytes(h_bytes))?;
        pos += 8;
        let nbytes = w.checked_mul(h).ok_or("pixel count overflow")?;
        let pixels = buf
            .get(pos..pos + nbytes)
            .ok_or("truncated PNG pixel payload")?
            .to_vec();
        pos += nbytes;
        images.push(Gray::new(w, h, pixels)?);
    }
    Ok(images)
}

#[test]
#[ignore = "53-page end-to-end Phase 3 test (requires tmp/ocr-ref); run with --release -- --ignored --nocapture"]
fn engine_end_to_end_53_pages() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf();
    let img_dir = repo_root.join("tmp/ocr-ref/pages/img");
    assert!(
        img_dir.exists(),
        "missing reference images at {}",
        img_dir.display()
    );

    let mut pngs: Vec<PathBuf> = fs::read_dir(&img_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "png"))
        .collect();
    pngs.sort();
    assert_eq!(pngs.len(), 53, "expected 53 reference PNGs");

    let images = load_pngs_gray(&pngs).unwrap();
    let engine = Engine::new(Options {
        threads: Some(4),
        ..Options::default()
    })
    .unwrap();

    let mut total_lines = 0usize;
    let mut total_tables = 0usize;
    let mut blank_count = 0usize;
    let mut times_ms = Vec::with_capacity(pngs.len());

    let t_all = Instant::now();
    for (path, gray) in pngs.iter().zip(images.iter()) {
        let page_id = path.file_stem().unwrap().to_str().unwrap();
        let page = engine.recognize_gray(gray, None).unwrap();
        times_ms.push(page.timings.total_ms);
        total_lines += page.lines.len();
        total_tables += page.tables.len();

        if page_id.starts_with("blank") {
            blank_count += 1;
            assert!(
                page.markdown.trim().is_empty(),
                "blank page {page_id} produced non-empty markdown: {:?}",
                page.markdown
            );
        } else {
            assert!(
                !page.markdown.trim().is_empty(),
                "non-blank page {page_id} produced empty markdown"
            );
        }
    }
    let wall_ms = t_all.elapsed().as_secs_f64() * 1e3;
    times_ms.sort_by(f64::total_cmp);
    let median_ms = times_ms[times_ms.len() / 2];

    println!(
        "Phase 3 end-to-end 53 pages: total_lines={total_lines}, total_tables={total_tables}, \
         blanks={blank_count}/3 clean, median={median_ms:.1} ms, wall={wall_ms:.1} ms"
    );
    assert_eq!(blank_count, 3);
}
