//! Stage verification tests for `markitfast_ocr::recognize`.
//!
//! Includes self-contained unit tests (empty boxes, blank crop, synthetic crop,
//! cancellation, and invalid inputs) plus a 53-page stage comparison against
//! `benchmarks/ocr/.stage_ref/indra_stages/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use markitfast_ocr::Error;
use markitfast_ocr::detect::detect;
use markitfast_ocr::model::ModelRunner;
use markitfast_ocr::raster::{BorderMode, Gray};
use markitfast_ocr::recognize::{
    LINE_HEIGHT, REC_WINDOW, RecognizeOptions, crop_line, recognize, recognize_boxes,
};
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

    /// Decode a batch of PNG files into grayscale [`Gray`] images using OpenCV via
    /// the reference Python venv (falling back to system `python3` with PIL/cv2).
    pub fn load_pngs_gray(paths: &[PathBuf]) -> HashMap<String, Gray> {
        let venv_py = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("venv")
            .join("bin")
            .join("python");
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

    /// Simple Levenshtein edit distance on Unicode scalar values.
    pub fn char_edit_distance(a: &str, b: &str) -> usize {
        let a_chars: Vec<char> = a.chars().collect();
        let b_chars: Vec<char> = b.chars().collect();
        if a_chars.is_empty() {
            return b_chars.len();
        }
        if b_chars.is_empty() {
            return a_chars.len();
        }
        let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
        let mut curr = vec![0usize; b_chars.len() + 1];
        for (i, &ac) in a_chars.iter().enumerate() {
            curr[0] = i + 1;
            for (j, &bc) in b_chars.iter().enumerate() {
                let cost = usize::from(ac != bc);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        prev[b_chars.len()]
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "JSON reference coordinates and confidences fit in f32"
    )]
    pub fn json_f32(v: &Value) -> f32 {
        v.as_f64().unwrap() as f32
    }
}

#[test]
fn empty_box_list_returns_empty() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let gray = Gray::filled(200, 100, 255).unwrap();
    let lines = recognize_boxes(&runner, &gray, &[], &RecognizeOptions::default(), None).unwrap();
    assert!(lines.is_empty());
}

#[test]
fn blank_crop_produces_empty_text() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let gray = Gray::filled(400, 120, 255).unwrap();
    let boxes = [[20.0_f32, 40.0, 380.0, 72.0]];
    let lines =
        recognize_boxes(&runner, &gray, &boxes, &RecognizeOptions::default(), None).unwrap();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].text.is_empty(),
        "expected empty text on blank crop, got {:?} (conf={})",
        lines[0].text,
        lines[0].conf
    );
    assert!(lines[0].tokens.is_empty());
}

#[test]
fn synthetic_crop_and_cancel_callback() {
    let runner = ModelRunner::with_threads(2).unwrap();
    // Draw a few crisp vertical strokes on white paper.
    let mut gray = Gray::filled(320, 120, 255).unwrap();
    for x_start in [40, 60, 80, 100] {
        for y in 42..74 {
            let row = gray.row_mut(y).unwrap();
            for px in &mut row[x_start..x_start + 4] {
                *px = 15;
            }
        }
    }

    let boxes = [[30.0_f32, 40.0, 120.0, 76.0], [10.0_f32, 10.0, 300.0, 35.0]];
    let lines =
        recognize_boxes(&runner, &gray, &boxes, &RecognizeOptions::default(), None).unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].box_coords, boxes[0]);
    assert!(lines[0].conf >= 0.0 && lines[0].conf <= 1.0);

    // Cancel callback firing on first batch must return Error::Cancelled.
    let mut calls = 0usize;
    let mut cancel = || {
        calls += 1;
        true
    };
    let err = recognize_boxes(
        &runner,
        &gray,
        &boxes,
        &RecognizeOptions::default(),
        Some(&mut cancel),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
    assert_eq!(calls, 1);
}

#[test]
fn crop_line_and_options_validation() {
    let runner = ModelRunner::with_threads(1).unwrap();
    let gray = Gray::filled(100, 60, 240).unwrap();

    // Out-of-bounds box is safely padded with paper.
    let crop = crop_line(
        &gray,
        [-10.0, -5.0, 110.0, 65.0],
        LINE_HEIGHT,
        REC_WINDOW,
        None,
    )
    .unwrap();
    assert_eq!(crop.height, LINE_HEIGHT * REC_WINDOW);
    assert!(crop.width >= 8);

    // Non-finite coordinates rejected.
    assert!(matches!(
        crop_line(
            &gray,
            [f32::NAN, 0.0, 10.0, 10.0],
            LINE_HEIGHT,
            REC_WINDOW,
            None
        ),
        Err(Error::InvalidInput(_))
    ));

    // max_batch == 0 rejected.
    let bad_opts = RecognizeOptions {
        max_batch: 0,
        ..RecognizeOptions::default()
    };
    assert!(matches!(
        recognize_boxes(&runner, &gray, &[[0.0, 0.0, 50.0, 20.0]], &bad_opts, None),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
#[ignore = "53-page M2 benchmark (requires .stage_ref); run with --release -- --ignored --nocapture"]
fn recognize_stage_53_pages_against_python_boxes() {
    use helpers::{char_edit_distance, json_f32, load_pngs_gray, pages_img_dir, stages_dir};

    let sdir = stages_dir();
    let idir = pages_img_dir();
    let index_path = sdir.join("index.json");
    if !index_path.exists() || !idir.exists() {
        eprintln!(
            "skipping 53-page recognize stage test: {} or {} not present",
            index_path.display(),
            idir.display()
        );
        return;
    }

    let index: Value =
        serde_json::from_str(&fs::read_to_string(&index_path).expect("read index.json"))
            .expect("parse index.json");
    let pages = index["pages"].as_array().expect("pages array");
    assert_eq!(pages.len(), 53, "expected 53 benchmark pages");

    let mut page_records: Vec<Value> = Vec::with_capacity(pages.len());
    let mut img_paths: Vec<PathBuf> = Vec::with_capacity(pages.len());
    for entry in pages {
        let file = entry["file"].as_str().unwrap();
        let rec: Value =
            serde_json::from_str(&fs::read_to_string(sdir.join(file)).unwrap()).unwrap();
        let filename = rec["image"]["filename"].as_str().unwrap();
        img_paths.push(idir.join(filename));
        page_records.push(rec);
    }

    let images = load_pngs_gray(&img_paths);
    let runner = ModelRunner::with_threads(4).unwrap();
    let opts = RecognizeOptions::default();

    let mut total_lines = 0usize;
    let mut exact_lines = 0usize;
    let mut total_py_chars = 0usize;
    let mut total_char_edits = 0usize;
    let mut max_conf_diff = 0.0_f32;
    let mut sample_diffs: Vec<String> = Vec::new();

    for rec in &page_records {
        let page_id = rec["page_id"].as_str().unwrap();
        let filename = rec["image"]["filename"].as_str().unwrap();
        let raw_gray = images.get(filename).expect("loaded image");

        // Reproduce Python's upright + deskewed page image before detect/recognize.
        let chosen_k = u8::try_from(rec["orient"]["chosen_k"].as_u64().unwrap_or(0) % 4).unwrap();
        let final_skew = rec["orient"]["final_skew_deg"].as_f64().unwrap_or(0.0);
        let mut gray_u = if chosen_k != 0 {
            raw_gray.rot90(chosen_k).unwrap()
        } else {
            raw_gray.clone()
        };
        if final_skew.abs() > 0.0 {
            gray_u = gray_u.rotate(final_skew, BorderMode::Replicate).unwrap();
        }

        let py_lines = rec["recognize"]["lines"].as_array().unwrap();
        let boxes: Vec<[f32; 4]> = py_lines
            .iter()
            .map(|ln| {
                let b = ln["box"].as_array().unwrap();
                [
                    json_f32(&b[0]),
                    json_f32(&b[1]),
                    json_f32(&b[2]),
                    json_f32(&b[3]),
                ]
            })
            .collect();

        let rust_lines = recognize_boxes(&runner, &gray_u, &boxes, &opts, None).unwrap();
        assert_eq!(rust_lines.len(), py_lines.len());

        if page_id.starts_with("blank") {
            assert!(
                rust_lines.is_empty(),
                "blank page {page_id} should have 0 boxes"
            );
            continue;
        }

        for (i, (r_ln, p_ln)) in rust_lines.iter().zip(py_lines.iter()).enumerate() {
            let py_text = p_ln["text"].as_str().unwrap();
            let py_conf = json_f32(&p_ln["conf"]);
            total_lines += 1;
            total_py_chars += py_text.chars().count();
            let edits = char_edit_distance(py_text, &r_ln.text);
            total_char_edits += edits;
            if edits == 0 {
                exact_lines += 1;
            } else if sample_diffs.len() < 15 {
                sample_diffs.push(format!(
                    "  {page_id}[{i}] edits={edits} conf=({py_conf:.4} vs {:.4})\n    py:   {py_text:?}\n    rust: {:?}",
                    r_ln.conf, r_ln.text
                ));
            }
            let cdiff = (py_conf - r_ln.conf).abs();
            if cdiff > max_conf_diff {
                max_conf_diff = cdiff;
            }
        }
    }

    let char_match_pct = 100.0 * (1.0 - (total_char_edits as f64) / (total_py_chars.max(1) as f64));
    let exact_line_pct = 100.0 * (exact_lines as f64) / (total_lines.max(1) as f64);
    println!(
        "\nRecognize stage (53 pages, Python boxes): {exact_lines}/{total_lines} exact lines ({exact_line_pct:.2}%), \
         char match = {char_match_pct:.4}% ({total_char_edits} edits / {total_py_chars} chars), max conf diff = {max_conf_diff:.4}"
    );
    if !sample_diffs.is_empty() {
        println!("Sample diffs:\n{}", sample_diffs.join("\n"));
    }

    assert!(
        char_match_pct >= 99.5,
        "character match rate {char_match_pct:.4}% below 99.5% threshold"
    );
}

#[test]
#[ignore = "53-page M2 benchmark (requires .stage_ref); run with --release -- --ignored --nocapture"]
fn detect_and_recognize_end_to_end_53_pages() {
    use helpers::{load_pngs_gray, pages_img_dir, stages_dir};

    let sdir = stages_dir();
    let idir = pages_img_dir();
    let index_path = sdir.join("index.json");
    if !index_path.exists() || !idir.exists() {
        eprintln!(
            "skipping 53-page end-to-end detect+recognize test: {} or {} not present",
            index_path.display(),
            idir.display()
        );
        return;
    }

    let index: Value =
        serde_json::from_str(&fs::read_to_string(&index_path).expect("read index.json"))
            .expect("parse index.json");
    let pages = index["pages"].as_array().expect("pages array");
    assert_eq!(pages.len(), 53, "expected 53 benchmark pages");

    let mut page_records: Vec<Value> = Vec::with_capacity(pages.len());
    let mut img_paths: Vec<PathBuf> = Vec::with_capacity(pages.len());
    for entry in pages {
        let file = entry["file"].as_str().unwrap();
        let rec: Value =
            serde_json::from_str(&fs::read_to_string(sdir.join(file)).unwrap()).unwrap();
        let filename = rec["image"]["filename"].as_str().unwrap();
        img_paths.push(idir.join(filename));
        page_records.push(rec);
    }

    let images = load_pngs_gray(&img_paths);
    let runner = ModelRunner::with_threads(4).unwrap();
    let opts = RecognizeOptions::default();

    let mut total_det_lines = 0usize;
    let mut total_py_lines = 0usize;
    let mut total_non_empty = 0usize;
    let mut blank_lines = 0usize;

    for rec in &page_records {
        let page_id = rec["page_id"].as_str().unwrap();
        let filename = rec["image"]["filename"].as_str().unwrap();
        let raw_gray = images.get(filename).expect("loaded image");

        let chosen_k = u8::try_from(rec["orient"]["chosen_k"].as_u64().unwrap_or(0) % 4).unwrap();
        let final_skew = rec["orient"]["final_skew_deg"].as_f64().unwrap_or(0.0);
        let mut gray_u = if chosen_k != 0 {
            raw_gray.rot90(chosen_k).unwrap()
        } else {
            raw_gray.clone()
        };
        if final_skew.abs() > 0.0 {
            gray_u = gray_u.rotate(final_skew, BorderMode::Replicate).unwrap();
        }

        let det = detect(&runner, &gray_u).unwrap();
        let lines = recognize(&runner, &gray_u, &det.lines, &opts, None).unwrap();

        if page_id.starts_with("blank") {
            blank_lines += lines.len();
            assert!(
                lines.is_empty(),
                "blank page {page_id} produced {} lines",
                lines.len()
            );
            continue;
        }

        let py_count = usize::try_from(rec["detect"]["num_boxes"].as_u64().unwrap()).unwrap();
        total_py_lines += py_count;
        total_det_lines += det.lines.len();
        total_non_empty += lines.iter().filter(|l| !l.text.is_empty()).count();
    }

    println!(
        "\nEnd-to-end detect+recognize (53 pages): {total_det_lines} Rust lines vs {total_py_lines} Python lines \
         ({total_non_empty} non-empty, blank_lines={blank_lines})"
    );
    assert_eq!(blank_lines, 0, "blank pages must produce 0 lines");
}
