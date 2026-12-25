//! Stage verification tests for `markitfast_ocr::detect`.
//!
//! Includes self-contained unit/integration tests that always run, plus the
//! 53-page M2 gate comparison against Python Indra Tiny's saved `detect` boxes
//! in `benchmarks/ocr/.stage_ref/indra_stages/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use markitfast_ocr::detect::{
    DEFAULT_MIN_AREA, DEFAULT_THRESH, DetectOptions, LineBox, decode_det_output, detect,
    detect_with_options,
};
use markitfast_ocr::error::Error;
use markitfast_ocr::model::{DetOutput, ModelRunner};
use markitfast_ocr::raster::{BorderMode, Gray};

fn repo_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn box_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let union = area_a + area_b - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// Decode a list of PNGs into grayscale `Gray` images using Python OpenCV
/// (`cv2.imread(..., cv2.IMREAD_GRAYSCALE)`), matching `record_stage_ref.py`.
fn load_pngs_via_python(python: &Path, paths: &[PathBuf]) -> Result<Vec<Gray>, String> {
    let script = r#"
import sys, struct, cv2
out = sys.stdout.buffer
for p in sys.argv[1:]:
    g = cv2.imread(p, cv2.IMREAD_GRAYSCALE)
    if g is None:
        raise RuntimeError(f"failed to read {p}")
    h, w = g.shape[:2]
    out.write(struct.pack("<II", w, h))
    out.write(g.tobytes())
"#;
    let output = Command::new(python)
        .arg("-c")
        .arg(script)
        .args(paths)
        .output()
        .map_err(|err| format!("failed to spawn python to decode PNG fixtures: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "python PNG decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let buf = output.stdout;
    let mut offset = 0usize;
    let mut images = Vec::with_capacity(paths.len());
    for p in paths {
        let header = buf
            .get(offset..offset + 8)
            .ok_or_else(|| format!("truncated header for {}", p.display()))?;
        let w_bytes: [u8; 4] = header
            .get(0..4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| format!("invalid width header for {}", p.display()))?;
        let h_bytes: [u8; 4] = header
            .get(4..8)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| format!("invalid height header for {}", p.display()))?;
        let w = u32::from_le_bytes(w_bytes) as usize;
        let h = u32::from_le_bytes(h_bytes) as usize;
        offset += 8;
        let n = w * h;
        let pixels = buf
            .get(offset..offset + n)
            .ok_or_else(|| format!("truncated pixel data for {}", p.display()))?;
        offset += n;
        let gray = Gray::new(w, h, pixels.to_vec())
            .map_err(|err| format!("invalid Gray image for {}: {err}", p.display()))?;
        images.push(gray);
    }
    if offset != buf.len() {
        return Err("unexpected trailing bytes from decoder".to_string());
    }
    Ok(images)
}

#[test]
fn blank_image_produces_zero_lines() {
    let runner = ModelRunner::with_threads(2).expect("runner");
    let blank = Gray::filled(800, 1000, 255).expect("blank gray");
    let res = detect(&runner, &blank).expect("detect blank");
    assert!(
        res.lines.is_empty(),
        "expected 0 lines on blank image, got {}",
        res.lines.len()
    );
    assert!(res.pictures.is_empty());
}

#[test]
fn tiny_images_run_without_error() {
    let runner = ModelRunner::with_threads(2).expect("runner");
    for &(w, h) in &[(1, 1), (4, 4), (16, 16), (32, 32)] {
        let tiny = Gray::filled(w, h, 255).expect("tiny gray");
        let res = detect(&runner, &tiny).expect("detect tiny");
        assert!(
            res.lines.is_empty(),
            "expected 0 lines on {w}x{h} blank image, got {}",
            res.lines.len()
        );
    }
}

#[test]
fn decode_multi_line_synthetic_output() {
    let h = 32;
    let w = 64;
    let plane = h * w;
    let mut data = vec![-8.0_f32; 3 * plane];

    // Two separated horizontal core bands.
    for &(r0, r1, c0, c1, dist) in &[
        (4usize, 6usize, 5usize, 40usize, 5.0_f32),
        (18, 20, 8, 52, 6.0),
    ] {
        for r in r0..r1 {
            for c in c0..c1 {
                let idx = r * w + c;
                data[idx] = 4.0;
                data[plane + idx] = dist;
                data[2 * plane + idx] = dist;
            }
        }
    }

    let det_out = DetOutput {
        channels: 3,
        height: h,
        width: w,
        data,
    };
    let boxes =
        decode_det_output(&det_out, DEFAULT_THRESH, DEFAULT_MIN_AREA, 0.0, 0.0).expect("decode");
    assert_eq!(boxes.len(), 2);
    for b in &boxes {
        assert!(b.width() > 50.0);
        assert!(b.height() >= 9.0);
        assert!(b.score > 0.95);
    }
}

#[test]
fn cancel_callback_aborts_cleanly() {
    let runner = ModelRunner::with_threads(1).expect("runner");
    let blank = Gray::filled(128, 128, 255).expect("gray");
    let mut cancel = || true;
    let err = detect_with_options(
        &runner,
        &blank,
        &DetectOptions::default(),
        Some(&mut cancel),
    )
    .expect_err("should cancel");
    assert!(matches!(err, Error::Cancelled));
}

#[test]
#[ignore = "53-page M2 detect gate (requires .stage_ref); run with -- --ignored --nocapture"]
fn m2_detect_matches_indra_stages_on_53_pages() {
    let root = repo_root();
    let stages_dir = root.join("benchmarks/ocr/.stage_ref/indra_stages");
    let index_path = stages_dir.join("index.json");
    let img_dir = root.join("tmp/ocr-ref/pages/img");
    let venv_python = root.join("tmp/ocr-ref/indra/venv/bin/python");

    if !index_path.exists() || !img_dir.exists() || !venv_python.exists() {
        eprintln!(
            "Skipping 53-page M2 detect stage test: missing .stage_ref or tmp/ocr-ref fixtures"
        );
        return;
    }

    let index_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&index_path).expect("read index.json"))
            .expect("parse index.json");
    let pages = index_json["pages"]
        .as_array()
        .expect("index.json pages array");
    assert_eq!(pages.len(), 53, "expected 53 benchmark pages");

    // Load all per-page JSONs and image paths.
    let mut page_records = Vec::with_capacity(pages.len());
    let mut img_paths = Vec::with_capacity(pages.len());
    for entry in pages {
        let file = entry["file"].as_str().expect("page file");
        let rec: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(stages_dir.join(file)).expect("read page"))
                .expect("parse page");
        let img_name = rec["image"]["filename"].as_str().expect("image filename");
        img_paths.push(img_dir.join(img_name));
        page_records.push(rec);
    }

    let raw_images = load_pngs_via_python(&venv_python, &img_paths).expect("load PNGs");
    let runner = ModelRunner::with_threads(4).expect("runner");

    let mut total_py_boxes = 0usize;
    let mut total_rs_boxes = 0usize;
    let mut total_matched_90 = 0usize;
    let mut total_matched_1to1_90 = 0usize;
    let mut blank_pages = 0usize;
    let mut blank_lines = 0usize;

    let t0 = Instant::now();
    for (rec, raw_gray) in page_records.iter().zip(raw_images) {
        let page_id = rec["page_id"].as_str().expect("page_id");
        let orient = &rec["orient"];
        let chosen_k = orient["chosen_k"].as_i64().unwrap_or(0);
        let final_skew = orient["final_skew_deg"].as_f64().unwrap_or(0.0);

        // Reconstruct `gray_u` exactly as `record_stage_ref.py` / `OrtOCR._turn` did.
        let mut gray_u = if chosen_k == 4 {
            raw_gray.rot90(1).expect("rot90 vertical")
        } else if chosen_k != 0 {
            let turns = ((4 - (chosen_k.rem_euclid(4))) % 4) as u8;
            raw_gray.rot90(turns).expect("rot90")
        } else {
            raw_gray
        };
        if final_skew.abs() >= 0.3 {
            gray_u = gray_u
                .rotate(final_skew, BorderMode::Replicate)
                .expect("deskew rotate");
        }

        let exp_h = usize::try_from(orient["upright_shape"][0].as_u64().expect("upright h"))
            .expect("usize h");
        let exp_w = usize::try_from(orient["upright_shape"][1].as_u64().expect("upright w"))
            .expect("usize w");
        assert_eq!(
            (gray_u.height(), gray_u.width()),
            (exp_h, exp_w),
            "upright shape mismatch on {page_id}"
        );

        let det = detect(&runner, &gray_u).expect("rust detect");
        #[expect(
            clippy::cast_possible_truncation,
            reason = "JSON f64 coordinates narrowed to f32 for IoU comparison"
        )]
        let py_boxes: Vec<[f32; 4]> = rec["detect"]["boxes"]
            .as_array()
            .expect("detect.boxes")
            .iter()
            .map(|b| {
                [
                    b[0].as_f64().unwrap() as f32,
                    b[1].as_f64().unwrap() as f32,
                    b[2].as_f64().unwrap() as f32,
                    b[3].as_f64().unwrap() as f32,
                ]
            })
            .collect();

        if page_id.starts_with("blank") {
            blank_pages += 1;
            blank_lines += det.lines.len();
            assert!(
                det.lines.is_empty(),
                "blank page {page_id} produced {} lines",
                det.lines.len()
            );
            continue;
        }

        total_py_boxes += py_boxes.len();
        total_rs_boxes += det.lines.len();

        let rs_coords: Vec<[f32; 4]> = det.lines.iter().map(LineBox::coords).collect();

        // Best-IoU match per Python box.
        let mut page_matched = 0usize;
        for &pb in &py_boxes {
            let best = rs_coords
                .iter()
                .map(|&rb| box_iou(pb, rb))
                .fold(0.0_f32, f32::max);
            if best >= 0.90 {
                page_matched += 1;
            }
        }
        total_matched_90 += page_matched;

        // Also compute greedy 1-to-1 matching at >= 0.90 IoU.
        let mut used = vec![false; rs_coords.len()];
        let mut page_1to1 = 0usize;
        for &pb in &py_boxes {
            let mut best_idx = None;
            let mut best_iou = 0.0_f32;
            for (j, &rb) in rs_coords.iter().enumerate() {
                if used[j] {
                    continue;
                }
                let iou = box_iou(pb, rb);
                if iou > best_iou {
                    best_iou = iou;
                    best_idx = Some(j);
                }
            }
            if best_iou >= 0.90
                && let Some(j) = best_idx
            {
                used[j] = true;
                page_1to1 += 1;
            }
        }
        total_matched_1to1_90 += page_1to1;

        if page_matched < py_boxes.len() || det.lines.len() != py_boxes.len() {
            let pct = if py_boxes.is_empty() {
                100.0
            } else {
                100.0 * (page_matched as f64) / (py_boxes.len() as f64)
            };
            println!(
                "  {page_id}: py={} rs={} matched>=0.90={page_matched} ({pct:.2}%) 1to1={page_1to1}",
                py_boxes.len(),
                det.lines.len()
            );
            if pct < 95.0 {
                let mut misses: Vec<(f32, [f32; 4], [f32; 4])> = py_boxes
                    .iter()
                    .map(|&pb| {
                        let (best_iou, best_rb) = rs_coords
                            .iter()
                            .map(|&rb| (box_iou(pb, rb), rb))
                            .max_by(|a, b| a.0.total_cmp(&b.0))
                            .unwrap_or((0.0, [0.0; 4]));
                        (best_iou, pb, best_rb)
                    })
                    .filter(|(iou, _, _)| *iou < 0.90)
                    .collect();
                misses.sort_by(|a, b| a.0.total_cmp(&b.0));
                for (iou, pb, rb) in misses.iter().take(5) {
                    println!("    miss iou={iou:.3} py={pb:?} rs={rb:?}");
                }
            }
        }
    }
    let elapsed = t0.elapsed();

    let match_pct = 100.0 * (total_matched_90 as f64) / (total_py_boxes as f64);
    let match_1to1_pct = 100.0 * (total_matched_1to1_90 as f64) / (total_py_boxes as f64);
    println!(
        "M2 detect summary (53 pages, {elapsed:?}): py_boxes={total_py_boxes} rs_boxes={total_rs_boxes} matched>=90%_IoU={total_matched_90}/{total_py_boxes} ({match_pct:.3}%) 1to1={total_matched_1to1_90}/{total_py_boxes} ({match_1to1_pct:.3}%) blank_pages={blank_pages} blank_lines={blank_lines}"
    );

    assert_eq!(blank_pages, 3, "expected 3 blank pages");
    assert_eq!(blank_lines, 0, "blank pages must produce 0 lines");
    assert!(
        match_pct >= 99.0,
        "M2 detect gate failed: {match_pct:.3}% < 99.0%"
    );
    assert!(
        match_1to1_pct >= 99.0,
        "M2 detect 1-to-1 gate failed: {match_1to1_pct:.3}% < 99.0%"
    );
}
