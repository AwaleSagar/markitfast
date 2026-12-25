//! Stage verification tests for `markitfast_ocr::layout`.
//!
//! Includes fast self-contained unit tests (empty page, single column,
//! two-column ordering, line splitting/tidying, cancellation) plus the
//! 53-page M3 layout gate comparing Rust's reading order and block grouping
//! against Python Indra Tiny on all 53 benchmark pages in
//! `benchmarks/ocr/.stage_ref/indra_stages/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use markitfast_ocr::Error;
use markitfast_ocr::detect::PictureBox;
use markitfast_ocr::layout::{
    BlockKind, LayoutOptions, MAX_LAYOUT_LINES, SPLIT_GAP, layout, split_and_tidy_lines, split_line,
};
use markitfast_ocr::model::ModelRunner;
use markitfast_ocr::raster::{BorderMode, Gray};
use markitfast_ocr::recognize::{RecognizeOptions, RecognizedLine, Token, Vocab, recognize_boxes};
use serde_json::Value;

#[cfg(test)]
mod helpers {
    use super::*;

    pub fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
    }

    pub fn stages_dir() -> PathBuf {
        repo_root()
            .join("benchmarks")
            .join("ocr")
            .join(".stage_ref")
            .join("indra_stages")
    }

    pub fn pages_img_dir() -> PathBuf {
        repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("pages")
            .join("img")
    }

    fn indra_python() -> PathBuf {
        let venv_py = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("venv")
            .join("bin")
            .join("python");
        if venv_py.exists() {
            venv_py
        } else {
            PathBuf::from("python3")
        }
    }

    /// Decode a batch of PNG files into grayscale [`Gray`] images using OpenCV via
    /// the reference Python venv (falling back to system `python3`).
    pub fn load_pngs_gray(paths: &[PathBuf]) -> HashMap<String, Gray> {
        let python = indra_python();
        let script = r#"
import struct, sys, cv2
out = sys.stdout.buffer
for p in sys.argv[1:]:
    img = cv2.imread(p, cv2.IMREAD_GRAYSCALE)
    if img is None:
        raise RuntimeError(f"failed to read {p}")
    h, w = img.shape[:2]
    data = img.tobytes()
    out.write(struct.pack("<II", w, h))
    out.write(data)
out.flush()
"#;

        let output = Command::new(&python)
            .arg("-c")
            .arg(script)
            .args(paths)
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", python.display()));
        assert!(
            output.status.success(),
            "python PNG decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let buf = output.stdout;
        let mut pos = 0usize;
        let mut map = HashMap::with_capacity(paths.len());
        for path in paths {
            assert!(pos + 8 <= buf.len(), "truncated PNG decode stream");
            let w =
                usize::try_from(u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap())).unwrap();
            let h = usize::try_from(u32::from_le_bytes(
                buf[pos + 4..pos + 8].try_into().unwrap(),
            ))
            .unwrap();
            pos += 8;
            let nbytes = w * h;
            assert!(pos + nbytes <= buf.len(), "truncated pixel payload");
            let gray = Gray::new(w, h, buf[pos..pos + nbytes].to_vec()).unwrap();
            pos += nbytes;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            map.insert(name, gray);
        }
        assert_eq!(pos, buf.len(), "unexpected trailing bytes in decode stream");
        map
    }

    /// Run Python Indra Tiny's layout stage on the exact same saved `.stage_ref`
    /// `detect.boxes` (rounded to 2 decimal places in JSON) so we have an exact
    /// apples-to-apples reference without the 0.005 px JSON rounding artifact
    /// that shifts `order_top_down`'s half-line-height quantization in tables.
    pub fn python_layout_on_saved_boxes() -> HashMap<String, (Vec<usize>, Vec<String>)> {
        let python = indra_python();
        let stages = stages_dir();
        let imgs = pages_img_dir();
        let model_dir = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("indra_tiny");

        let script = r#"
import json, os, sys
from pathlib import Path
import cv2, numpy as np
os.environ["HF_HUB_OFFLINE"] = "1"
import indra_ocr
from indra_ocr import pipeline as pl
from indra_ocr.layout_post import page_blocks

stages_dir = Path(sys.argv[1])
img_dir = Path(sys.argv[2])
model_dir = Path(sys.argv[3])

conv = indra_ocr.load(str(model_dir), threads=2, variant="tiny", mode="ocr", furniture=True)
ocr = conv.ocr
idx = json.loads((stages_dir / "index.json").read_text(encoding="utf-8"))
out = {}
for entry in idx["pages"]:
    d = json.loads((stages_dir / entry["file"]).read_text(encoding="utf-8"))
    pid = d["page_id"]
    gray = cv2.imread(str(img_dir / d["image"]["filename"]), cv2.IMREAD_GRAYSCALE)
    skew = float(d["orient"].get("final_skew_deg", 0.0))
    gray_u = pl.rotate_page(gray, skew) if abs(skew) >= 0.3 else gray
    boxes = np.array(d["detect"]["boxes"], np.float32).reshape(-1, 4)
    if len(boxes) == 0:
        out[pid] = {"order": [], "labels": []}
        continue
    rec = ocr.recognize(gray_u, boxes)
    cuts = ocr.gutter_cuts(boxes, rec)
    nb, nrec = [], []
    for b, (text, conf, toks), at in zip(boxes, rec, cuts):
        for bx, tx, tk in ocr.split_line(b, toks, pl.SPLIT_GAP, at):
            nb.append(bx)
            nrec.append((tx, conf, tk))
    b2, r2 = pl.tidy_lines(np.array(nb, np.float32).reshape(-1, 4), nrec, False, ocr.vocab.index.get(" "))
    texts = [r[0] for r in r2]
    order, layout, _ = ocr.reading_order(b2, texts, (gray_u.shape[1], gray_u.shape[0]), gray_u, b2)
    if layout is not None:
        blks = page_blocks(b2, texts, order, layout[0], layout[1])
        labels = [b["label"] for b in blks]
    elif len(b2) == 1:
        labels = ["Text"]
    else:
        labels = []
    out[pid] = {"order": [int(i) for i in order], "labels": labels}
print(json.dumps(out))
"#;

        let output = Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&stages)
            .arg(&imgs)
            .arg(&model_dir)
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", python.display()));
        assert!(
            output.status.success(),
            "python reference layout failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        let obj = parsed.as_object().unwrap();
        let mut map = HashMap::with_capacity(obj.len());
        for (pid, val) in obj {
            let order: Vec<usize> = val["order"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| usize::try_from(v.as_u64().unwrap()).unwrap())
                .collect();
            let labels: Vec<String> = val["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            map.insert(pid.clone(), (order, labels));
        }
        map
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "JSON reference coordinates fit cleanly in f32"
    )]
    pub fn json_f32(v: &Value) -> f32 {
        v.as_f64().unwrap() as f32
    }

    pub fn make_line(box_coords: [f32; 4], text: &str) -> RecognizedLine {
        RecognizedLine {
            box_coords,
            text: text.to_string(),
            conf: 0.99,
            tokens: Vec::new(),
        }
    }
}

#[test]
fn empty_page_returns_empty_layout() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let res = layout(
        &runner,
        None,
        (1654, 2339),
        &[],
        &[],
        &LayoutOptions::default(),
        None,
    )
    .unwrap();
    assert!(res.lines.is_empty());
    assert!(res.order.is_empty());
    assert!(res.blocks.is_empty());
}

#[test]
fn single_line_returns_single_block() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let lines = [helpers::make_line(
        [100.0, 100.0, 600.0, 124.0],
        "Hello world.",
    )];
    let res = layout(
        &runner,
        None,
        (1654, 2339),
        &lines,
        &[],
        &LayoutOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(res.order, vec![0]);
    assert_eq!(res.blocks.len(), 1);
    assert_eq!(res.blocks[0].kind, BlockKind::Text);
    assert_eq!(res.blocks[0].text, "Hello world.");
}

#[test]
fn single_column_orders_top_to_bottom() {
    let runner = ModelRunner::with_threads(2).unwrap();
    // Provide 6 lines in shuffled order on a single-column page.
    let lines = [
        helpers::make_line(
            [150.0, 320.0, 1400.0, 344.0],
            "Line four continues the paragraph smoothly.",
        ),
        helpers::make_line(
            [150.0, 200.0, 1400.0, 224.0],
            "Line one starts the document body text.",
        ),
        helpers::make_line(
            [150.0, 400.0, 1100.0, 424.0],
            "Line six finishes the first paragraph.",
        ),
        helpers::make_line(
            [150.0, 240.0, 1400.0, 264.0],
            "Line two follows right beneath the first.",
        ),
        helpers::make_line(
            [150.0, 360.0, 1400.0, 384.0],
            "Line five keeps going across the page.",
        ),
        helpers::make_line(
            [150.0, 280.0, 1400.0, 304.0],
            "Line three is in the middle of the block.",
        ),
    ];

    let opts = LayoutOptions {
        split_and_tidy: false,
        ..LayoutOptions::default()
    };
    let res = layout(&runner, None, (1654, 2339), &lines, &[], &opts, None).unwrap();
    // Expected top-to-bottom order: indices 1, 3, 5, 0, 4, 2.
    assert_eq!(res.order, vec![1, 3, 5, 0, 4, 2]);
}

#[test]
fn two_column_orders_left_column_then_right_column() {
    let runner = ModelRunner::with_threads(2).unwrap();
    // Interleaved left/right column lines (as detection typically emits them).
    let mut lines = Vec::new();
    for row in 0..8 {
        let y0 = 180.0 + (row as f32) * 32.0;
        let y1 = y0 + 22.0;
        lines.push(helpers::make_line(
            [140.0, y0, 780.0, y1],
            &format!("Left column sentence number {row} with normal body text."),
        ));
        lines.push(helpers::make_line(
            [860.0, y0, 1500.0, y1],
            &format!("Right column sentence number {row} with normal body text."),
        ));
    }

    let opts = LayoutOptions {
        split_and_tidy: false,
        ..LayoutOptions::default()
    };
    let res = layout(&runner, None, (1654, 2339), &lines, &[], &opts, None).unwrap();
    let expected: Vec<usize> = (0..8)
        .map(|r| r * 2)
        .chain((0..8).map(|r| r * 2 + 1))
        .collect();
    assert_eq!(res.order, expected);
}

#[test]
fn split_and_tidy_splits_wide_gap_and_rejoins_bullet() {
    let vocab = Vocab::indra_tiny().unwrap();
    let tok_a = i32::try_from(vocab.chars().iter().position(|c| c == "A").unwrap()).unwrap() + 1;
    let tok_b = i32::try_from(vocab.chars().iter().position(|c| c == "B").unwrap()).unwrap() + 1;

    // Two characters separated by 120 px on a 20 px tall line (> 3.0 * 20 = 60 px).
    let wide = RecognizedLine {
        box_coords: [10.0, 100.0, 160.0, 120.0],
        text: "AB".to_string(),
        conf: 0.99,
        tokens: vec![
            Token { id: tok_a, x: 20.0 },
            Token {
                id: tok_b,
                x: 140.0,
            },
        ],
    };
    let parts = split_line(&wide, SPLIT_GAP, &[], vocab);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].text, "A");
    assert_eq!(parts[1].text, "B");

    // Tidy drops dot leaders and rejoins a lone bullet with the item beside it.
    let lines = vec![
        helpers::make_line([10.0, 10.0, 200.0, 30.0], "........"),
        helpers::make_line([10.0, 50.0, 25.0, 70.0], "•"),
        helpers::make_line([35.0, 50.0, 200.0, 70.0], "First item"),
    ];
    let tidied = split_and_tidy_lines(&lines, false, vocab);
    assert_eq!(tidied.len(), 1);
    assert_eq!(tidied[0].text, "• First item");
    assert!((tidied[0].box_coords[0] - 10.0).abs() < 1e-3);
    assert!((tidied[0].box_coords[2] - 200.0).abs() < 1e-3);
}

/// The layout model needs memory for every pair of lines, so it is skipped here.
#[test]
fn pages_with_too_many_lines_are_read_by_position() {
    let runner = ModelRunner::new();
    // Two columns of 800 lines, listed right column first.
    let lines: Vec<RecognizedLine> = [("R", 600.0_f32), ("L", 0.0)]
        .iter()
        .flat_map(|&(name, x)| {
            (0..800_u16).map(move |row| {
                let y = f32::from(row) * 11.0;
                RecognizedLine {
                    box_coords: [x, y, x + 500.0, y + 10.0],
                    text: format!("{name}{row}"),
                    conf: 0.9,
                    tokens: Vec::new(),
                }
            })
        })
        .collect();
    let options = LayoutOptions::default();
    let page = layout(&runner, None, (1100, 8800), &lines, &[], &options, None).unwrap();
    assert!(page.lines.len() > MAX_LAYOUT_LINES);
    assert!(page.class_logits.is_empty(), "the model must not run");
    let text: Vec<&str> = page.blocks.iter().map(|b| b.text.as_str()).collect();
    assert_eq!(text.len(), 2);
    assert!(text[0].starts_with("L0\nL1\n") && text[1].ends_with("R798\nR799"));
}

#[test]
fn cancel_callback_aborts_layout() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let lines = [
        helpers::make_line([100.0, 100.0, 500.0, 124.0], "First line"),
        helpers::make_line([100.0, 140.0, 500.0, 164.0], "Second line"),
    ];
    let mut cancelled = || true;
    let err = layout(
        &runner,
        None,
        (1654, 2339),
        &lines,
        &[],
        &LayoutOptions::default(),
        Some(&mut cancelled),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
}

#[test]
#[ignore = "53-page M3 layout gate (requires .stage_ref); run with --release -- --ignored --nocapture"]
fn m3_layout_gate_53_pages() {
    let stages_dir = helpers::stages_dir();
    let img_dir = helpers::pages_img_dir();
    assert!(
        stages_dir.exists(),
        "missing stage reference directory: {}",
        stages_dir.display()
    );
    assert!(
        img_dir.exists(),
        "missing benchmark images directory: {}",
        img_dir.display()
    );

    let index_path = stages_dir.join("index.json");
    let index: Value = serde_json::from_str(&fs::read_to_string(&index_path).unwrap()).unwrap();
    let pages = index["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 53, "expected 53 benchmark pages");

    let mut page_records: Vec<(String, Value)> = Vec::with_capacity(pages.len());
    let mut img_paths: Vec<PathBuf> = Vec::with_capacity(pages.len());
    for entry in pages {
        let file = entry["file"].as_str().unwrap();
        let rec: Value =
            serde_json::from_str(&fs::read_to_string(stages_dir.join(file)).unwrap()).unwrap();
        let img_name = rec["image"]["filename"].as_str().unwrap();
        img_paths.push(img_dir.join(img_name));
        page_records.push((rec["page_id"].as_str().unwrap().to_string(), rec));
    }

    let images = helpers::load_pngs_gray(&img_paths);
    let py_same_input = helpers::python_layout_on_saved_boxes();
    let runner = ModelRunner::with_threads(2).unwrap();

    let mut total_pages = 0usize;
    let mut same_input_order_matches = 0usize;
    let mut same_input_block_count_matches = 0usize;
    let mut same_input_block_label_matches = 0usize;
    let mut saved_ref_order_matches = 0usize;
    let mut two_col_total = 0usize;
    let mut two_col_matches = 0usize;
    let mut mismatches: Vec<String> = Vec::new();

    for (page_id, rec) in &page_records {
        total_pages += 1;
        let is_2col = page_id.contains("2col");
        if is_2col {
            two_col_total += 1;
        }

        let img_name = rec["image"]["filename"].as_str().unwrap();
        let raw_gray = images.get(img_name).expect("missing decoded image");

        // Reproduce the upright image on which detect/recognize/layout ran.
        let skew_deg = rec["orient"]["final_skew_deg"].as_f64().unwrap_or(0.0);
        let vertical = rec["orient"]["vertical"].as_bool().unwrap_or(false);
        let gray_u = if skew_deg.abs() >= 0.3 {
            raw_gray
                .rotate(skew_deg, BorderMode::Replicate)
                .expect("rotate failed")
        } else {
            raw_gray.clone()
        };

        let det_boxes: Vec<[f32; 4]> = rec["detect"]["boxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let arr = b.as_array().unwrap();
                [
                    helpers::json_f32(&arr[0]),
                    helpers::json_f32(&arr[1]),
                    helpers::json_f32(&arr[2]),
                    helpers::json_f32(&arr[3]),
                ]
            })
            .collect();

        let pictures: Vec<PictureBox> = rec["detect"]["pictures"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let arr = p.as_array().unwrap();
                PictureBox {
                    x0: helpers::json_f32(&arr[0]),
                    y0: helpers::json_f32(&arr[1]),
                    x1: helpers::json_f32(&arr[2]),
                    y1: helpers::json_f32(&arr[3]),
                }
            })
            .collect();

        let rec_lines = recognize_boxes(
            &runner,
            &gray_u,
            &det_boxes,
            &RecognizeOptions::default(),
            None,
        )
        .unwrap();

        let opts = LayoutOptions {
            split_and_tidy: true,
            vertical,
            table_heads: false,
        };
        let res = layout(
            &runner,
            Some(&gray_u),
            (gray_u.width(), gray_u.height()),
            &rec_lines,
            &pictures,
            &opts,
            None,
        )
        .unwrap();

        let (py_order, py_labels) = py_same_input
            .get(page_id)
            .expect("missing python reference entry");

        if &res.order == py_order {
            same_input_order_matches += 1;
            if is_2col {
                two_col_matches += 1;
            }
        } else {
            let first_diff = res
                .order
                .iter()
                .zip(py_order.iter())
                .position(|(a, b)| a != b);
            mismatches.push(format!(
                "{page_id}: rust_len={} py_len={} first_diff={first_diff:?} (rust_blocks={} py_blocks={})",
                res.order.len(),
                py_order.len(),
                res.blocks.len(),
                py_labels.len()
            ));
        }

        let rust_labels: Vec<&str> = res.blocks.iter().map(|b| b.kind.as_str()).collect();
        if rust_labels.len() == py_labels.len() {
            same_input_block_count_matches += 1;
            if rust_labels
                .iter()
                .zip(py_labels.iter())
                .all(|(a, b)| a == b)
            {
                same_input_block_label_matches += 1;
            }
        }

        let saved_order: Vec<usize> = rec["layout"]["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| usize::try_from(v.as_u64().unwrap()).unwrap())
            .collect();
        if res.order == saved_order {
            saved_ref_order_matches += 1;
        }
    }

    let order_pct = (same_input_order_matches as f64) * 100.0 / (total_pages as f64);
    let saved_pct = (saved_ref_order_matches as f64) * 100.0 / (total_pages as f64);
    let two_col_pct = if two_col_total > 0 {
        (two_col_matches as f64) * 100.0 / (two_col_total as f64)
    } else {
        100.0
    };

    println!("\n=== M3 Layout Gate (53 pages) ===");
    println!(
        "Reading order exact match vs Python (same saved detect.boxes): {same_input_order_matches}/{total_pages} ({order_pct:.2}%)"
    );
    println!("Two-column pages exact match: {two_col_matches}/{two_col_total} ({two_col_pct:.2}%)");
    println!(
        "Block count exact match (same input): {same_input_block_count_matches}/{total_pages}"
    );
    println!(
        "Block label exact match (same input): {same_input_block_label_matches}/{total_pages}"
    );
    println!(
        "Diagnostic vs unrounded saved layout.order: {saved_ref_order_matches}/{total_pages} ({saved_pct:.2}%; Python itself gets 43/53 on 2-decimal JSON boxes)"
    );
    if !mismatches.is_empty() {
        println!("Mismatches ({}):", mismatches.len());
        for m in &mismatches {
            println!("  - {m}");
        }
    }

    assert_eq!(
        two_col_matches, two_col_total,
        "M3 gate requires 100% of two-column pages in exact reading order"
    );
    assert!(
        order_pct >= 98.0,
        "M3 layout gate failed: reading order match {order_pct:.2}% < 98.0%"
    );
}
