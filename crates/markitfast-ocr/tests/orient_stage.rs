//! Stage verification tests for `markitfast_ocr::orient`.
//!
//! Includes fast self-contained unit/integration tests that always run, plus
//! the 53-page M3 orient gate comparing skew, probabilities, and 90°/180°/270°
//! turn correction against Python Indra Tiny.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use markitfast_ocr::error::Error;
use markitfast_ocr::model::ModelRunner;
use markitfast_ocr::orient::{
    DESKEW_MIN, ORIENT_SIDE, OrientOptions, PREVIEW_SIDE, SKEW_SIDE, apply_turn, estimate_skew,
    orient_input, preview, quarter_turns, rotate_page, unrotate_box, upright,
};
use markitfast_ocr::raster::{BorderMode, Gray};

fn repo_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Build a synthetic grayscale page with crisp horizontal dark text-like bars
/// on a white background.
fn synthetic_lines_page(width: usize, height: usize) -> markitfast_ocr::Result<Gray> {
    let mut data = vec![255_u8; width * height];
    for line_idx in 0..16 {
        let y0 = 60 + line_idx * 42;
        if y0 + 12 >= height {
            break;
        }
        for y in y0..y0 + 10 {
            for x in 60..(width.saturating_sub(60)) {
                // Break bars into word-like segments.
                if (x / 18) % 5 != 4
                    && let Some(px) = data.get_mut(y * width + x)
                {
                    *px = 20;
                }
            }
        }
    }
    Gray::new(width, height, data)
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
fn blank_image_has_zero_skew_and_zero_turn() {
    let runner = ModelRunner::with_threads(2).expect("runner");
    let blank = Gray::filled(800, 1000, 255).expect("blank gray");

    let skew = estimate_skew(&blank, SKEW_SIDE, None).expect("estimate_skew");
    assert_eq!(skew, 0.0, "blank page should have 0.0 skew");

    let res = upright(&runner, &blank, &OrientOptions::default(), None).expect("upright blank");
    assert_eq!(res.quarter_turns, 0);
    assert_eq!(res.rotation_deg, 0);
    assert_eq!(res.skew_deg, 0.0);
    assert!(!res.vertical);
    assert_eq!(res.image.width(), 800);
    assert_eq!(res.image.height(), 1000);
}

#[test]
fn synthetic_horizontal_lines_level_and_tilted_skew() {
    let level = synthetic_lines_page(600, 800).expect("synthetic page");
    let skew_level = estimate_skew(&level, 400, None).expect("level skew");
    assert!(
        skew_level.abs() <= 0.2,
        "expected ~0 deg skew on level synthetic lines, got {skew_level}"
    );

    // Tilt the synthetic page by +4.0 deg CCW; estimate_skew should return ~-4.0 deg
    // to rotate it back to level.
    let tilted = level
        .rotate(4.0, BorderMode::Constant(255))
        .expect("tilt page");
    let skew_tilted = estimate_skew(&tilted, 400, None).expect("tilted skew");
    assert!(
        (skew_tilted - (-4.0)).abs() <= 0.3,
        "expected ~-4.0 deg skew on +4 deg tilted lines, got {skew_tilted}"
    );

    // Tilt by -3.5 deg CCW; estimate_skew should return ~+3.5 deg.
    let tilted_neg = level
        .rotate(-3.5, BorderMode::Constant(255))
        .expect("tilt neg");
    let skew_neg = estimate_skew(&tilted_neg, 400, None).expect("tilted neg skew");
    assert!(
        (skew_neg - 3.5).abs() <= 0.3,
        "expected ~+3.5 deg skew on -3.5 deg tilted lines, got {skew_neg}"
    );
}

#[test]
fn quarter_turn_and_rotation_helpers() {
    assert_eq!(quarter_turns(0).expect("0"), 0);
    assert_eq!(quarter_turns(90).expect("90"), 1);
    assert_eq!(quarter_turns(180).expect("180"), 2);
    assert_eq!(quarter_turns(270).expect("270"), 3);
    assert_eq!(quarter_turns(360).expect("360"), 0);
    assert_eq!(quarter_turns(-90).expect("-90"), 3);
    assert!(quarter_turns(45).is_err());

    // Asymmetric marker image: single dark pixel at (1, 0) in a 4x3 image.
    let mut data = vec![255_u8; 4 * 3];
    data[1] = 0; // (x=1, y=0)
    let orig = Gray::new(4, 3, data).expect("orig");

    // Rotating content CCW by k quarter turns and then applying apply_turn(k)
    // must recover the exact original image for k in 0..=3.
    for k in 0..=3_u8 {
        let turned_content = orig.rot90(k).expect("rot90");
        let (restored, k_out, skew_out) =
            apply_turn(&turned_content, k, 0.0, None, 100, None).expect("apply_turn");
        assert_eq!(k_out, k);
        assert_eq!(skew_out, 0.0);
        assert_eq!(
            restored, orig,
            "apply_turn should invert rot90({k}) exactly"
        );
    }

    // Explicit rotation override via OrientOptions.
    let runner = ModelRunner::with_threads(2).expect("runner");
    let turned_90 = orig.rot90(1).expect("rot90 1");
    let opts = OrientOptions {
        rotation: Some(90),
        ..OrientOptions::default()
    };
    let res = upright(&runner, &turned_90, &opts, None).expect("upright explicit 90");
    assert_eq!(res.quarter_turns, 1);
    assert_eq!(res.rotation_deg, 90);
    assert!(res.probs.is_none());
    assert_eq!(res.image, orig);
}

#[test]
fn preview_orient_input_and_unrotate_box_behave_as_expected() {
    let small = Gray::filled(400, 300, 200).expect("small");
    let p_same = preview(&small, PREVIEW_SIDE).expect("preview no-op");
    assert_eq!(p_same.width(), 400);
    assert_eq!(p_same.height(), 300);

    let big = Gray::filled(2400, 1200, 128).expect("big");
    let p_down = preview(&big, 1200).expect("preview downscale");
    assert_eq!(p_down.width(), 1200);
    assert_eq!(p_down.height(), 600);

    let tensor = orient_input(&big, ORIENT_SIDE).expect("orient_input");
    assert_eq!(tensor.len(), ORIENT_SIDE * ORIENT_SIDE);
    // Top-left active area has ink = 1 - 128/255 (~0.498); bottom padded area is 0.0.
    assert!((tensor[0] - (1.0 - 128.0 / 255.0)).abs() < 1e-4);
    assert_eq!(tensor[ORIENT_SIDE * ORIENT_SIDE - 1], 0.0);

    // unrotate_box with 0 degrees is identity (rounded to 0.1).
    let b = [10.0_f32, 20.0, 110.0, 50.0];
    assert_eq!(unrotate_box(b, 0.0, 400, 300), b);

    // Rotating a centered box by small angle and unrotating stays centered and in bounds.
    let unrot = unrotate_box([150.0, 140.0, 250.0, 160.0], 2.0, 400, 300);
    assert!(unrot[0] >= 0.0 && unrot[2] <= 400.0);
    assert!(unrot[1] >= 0.0 && unrot[3] <= 300.0);
    assert!(unrot[2] > unrot[0] && unrot[3] > unrot[1]);

    // rotate_page preserves dimensions.
    let rot = rotate_page(&small, 1.5).expect("rotate_page");
    assert_eq!(rot.width(), small.width());
    assert_eq!(rot.height(), small.height());
}

#[test]
fn cancel_callback_aborts_orient_cleanly() {
    let runner = ModelRunner::with_threads(2).expect("runner");
    let page = synthetic_lines_page(400, 500).expect("synthetic page");
    let mut cancel = || true;

    let skew_err = estimate_skew(&page, 200, Some(&mut cancel)).expect_err("skew cancel");
    assert!(matches!(skew_err, Error::Cancelled));

    let upright_err = upright(&runner, &page, &OrientOptions::default(), Some(&mut cancel))
        .expect_err("upright cancel");
    assert!(matches!(upright_err, Error::Cancelled));
}

#[derive(Debug)]
struct PyRotatedOrient {
    page_id: String,
    rot_deg: u16,
    chosen_k: u8,
    final_rotation_deg: u16,
    final_skew_deg: f64,
}

/// Run Python Indra Tiny's orientation stage on each non-blank page rotated
/// counter-clockwise by 90°, 180°, and 270°, returning Python's predictions.
fn run_python_rotated_orient(
    python: &Path,
    model_dir: &Path,
    pages: &[(String, PathBuf)],
) -> Result<Vec<PyRotatedOrient>, String> {
    let script = r#"
import json, os, sys
os.environ["HF_HUB_OFFLINE"] = "1"
import cv2
import numpy as np
import indra_ocr
from indra_ocr import pipeline as pl

model_dir = sys.argv[1]
items = json.loads(sys.argv[2])
conv = indra_ocr.load(model_dir, threads=2, variant="tiny", mode="ocr", furniture=True)
ocr = conv.ocr

out = []
for page_id, img_path in items:
    orig = cv2.imread(img_path, cv2.IMREAD_GRAYSCALE)
    if orig is None:
        raise RuntimeError(f"failed to read {img_path}")
    for rot_k in (1, 2, 3):
        gray = np.ascontiguousarray(np.rot90(orig, rot_k))
        small = pl.preview(gray)
        init_skew = float(pl.estimate_skew(small, pool=getattr(ocr, "pool", None)))
        orient_img = pl.rotate_page(small, init_skew) if abs(init_skew) >= pl.DESKEW_MIN else small
        probs = ocr.orientation_probs(orient_img)
        k = 0
        if probs is not None:
            k = int(probs.argmax())
            if probs[k] <= ocr.orient_min:
                sideways = float(probs[1] + probs[3] + (probs[pl.VERTICAL] if len(probs) > pl.VERTICAL else 0.0))
                k = ocr.read_turn(gray, init_skew, small, probs) if sideways >= pl.SIDEWAYS_MASS else 0
            elif k == 2:
                k = ocr.read_half_turn(gray, init_skew, small)
        _, k, final_skew = ocr._turn(gray, k, init_skew, small)
        final_rot = 0 if k == pl.VERTICAL else 90 * k
        out.append({
            "page_id": page_id,
            "rot_deg": 90 * rot_k,
            "chosen_k": int(k),
            "final_rotation_deg": int(final_rot),
            "final_skew_deg": round(float(final_skew), 2),
        })

sys.stdout.write(json.dumps(out))
"#;
    let payload: Vec<(&str, String)> = pages
        .iter()
        .map(|(id, p)| (id.as_str(), p.to_string_lossy().into_owned()))
        .collect();
    let payload_json =
        serde_json::to_string(&payload).map_err(|e| format!("serialize payload: {e}"))?;

    let output = Command::new(python)
        .arg("-c")
        .arg(script)
        .arg(model_dir)
        .arg(&payload_json)
        .output()
        .map_err(|err| format!("failed to spawn python for rotated orient gate: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "python rotated orient failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let raw: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("parse python rotated orient json: {e}"))?;
    let mut results = Vec::with_capacity(raw.len());
    for entry in raw {
        let page_id = entry
            .get("page_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let rot_deg = entry
            .get("rot_deg")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(0);
        let chosen_k = entry
            .get("chosen_k")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0);
        let final_rotation_deg = entry
            .get("final_rotation_deg")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(0);
        let final_skew_deg = entry
            .get("final_skew_deg")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
        results.push(PyRotatedOrient {
            page_id,
            rot_deg,
            chosen_k,
            final_rotation_deg,
            final_skew_deg,
        });
    }
    Ok(results)
}

#[test]
#[ignore = "53-page M3 orient gate (requires .stage_ref); run with --release -- --ignored --nocapture"]
fn m3_orient_gate_53_pages_and_rotations() {
    let root = repo_root();
    let stages_dir = root.join("benchmarks/ocr/.stage_ref/indra_stages");
    let img_dir = root.join("tmp/ocr-ref/pages/img");
    let python = root.join("tmp/ocr-ref/indra/venv/bin/python");
    let model_dir = root.join("tmp/ocr-ref/indra/indra_tiny");

    assert!(
        stages_dir.exists(),
        "missing stage reference dir {}",
        stages_dir.display()
    );
    assert!(
        python.exists(),
        "missing reference python {}",
        python.display()
    );

    let index_raw =
        fs::read_to_string(stages_dir.join("index.json")).expect("read indra_stages/index.json");
    let index_json: serde_json::Value =
        serde_json::from_str(&index_raw).expect("parse indra_stages/index.json");
    let pages_arr = index_json["pages"].as_array().expect("pages array");

    let mut page_ids = Vec::with_capacity(pages_arr.len());
    let mut img_paths = Vec::with_capacity(pages_arr.len());
    let mut stage_jsons = Vec::with_capacity(pages_arr.len());

    for entry in pages_arr {
        let page_id = entry["page_id"].as_str().expect("page_id").to_string();
        let stage_path = stages_dir.join(format!("{page_id}.json"));
        let stage_raw = fs::read_to_string(&stage_path).expect("read stage json");
        let stage_val: serde_json::Value =
            serde_json::from_str(&stage_raw).expect("parse stage json");
        let img_filename = stage_val["image"]["filename"]
            .as_str()
            .expect("image.filename");
        page_ids.push(page_id);
        img_paths.push(img_dir.join(img_filename));
        stage_jsons.push(stage_val);
    }

    let images = load_pngs_via_python(&python, &img_paths).expect("decode benchmark PNGs");
    let runner = ModelRunner::with_threads(2).expect("runner");
    let opts = OrientOptions::default();

    // Part 1: Compare all 53 upright benchmark pages against saved Python `orient`.
    let t0 = Instant::now();
    let mut turn_exact = 0usize;
    let mut skew_exact_01 = 0usize;
    let mut max_init_skew_diff = 0.0_f64;
    let mut max_final_skew_diff = 0.0_f64;
    let mut max_prob_diff = 0.0_f32;
    let mut skew_mismatches = Vec::new();
    let mut non_blank_pages: Vec<(usize, String, PathBuf)> = Vec::new();

    for (idx, ((page_id, gray), stage_val)) in page_ids
        .iter()
        .zip(images.iter())
        .zip(stage_jsons.iter())
        .enumerate()
    {
        let orient_ref = &stage_val["orient"];
        let ref_init_skew = orient_ref["initial_skew_deg"].as_f64().expect("init skew");
        let ref_final_skew = orient_ref["final_skew_deg"].as_f64().expect("final skew");
        let ref_k = u8::try_from(orient_ref["chosen_k"].as_u64().expect("chosen_k"))
            .expect("chosen_k fits u8");
        let ref_probs: Vec<f32> = orient_ref["orient_probs"]
            .as_array()
            .expect("orient_probs")
            .iter()
            .map(|v| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "probability in [0.0, 1.0] fits in f32"
                )]
                {
                    v.as_f64().expect("prob") as f32
                }
            })
            .collect();

        let res = upright(&runner, gray, &opts, None).expect("rust upright");
        if res.quarter_turns == ref_k {
            turn_exact += 1;
        }
        let init_diff = (res.initial_skew_deg - ref_init_skew).abs();
        let final_diff = (res.skew_deg - ref_final_skew).abs();
        max_init_skew_diff = max_init_skew_diff.max(init_diff);
        max_final_skew_diff = max_final_skew_diff.max(final_diff);
        if final_diff <= 0.1 + 1e-6 {
            skew_exact_01 += 1;
        } else {
            skew_mismatches.push(format!(
                "{page_id}: rust_skew={:.2} (init={:.2}) vs py_skew={:.2} (init={:.2})",
                res.skew_deg, res.initial_skew_deg, ref_final_skew, ref_init_skew
            ));
        }

        if let Some(probs) = res.probs {
            for (rp, pp) in probs.iter().zip(ref_probs.iter()) {
                max_prob_diff = max_prob_diff.max((rp - pp).abs());
            }
        }

        if !page_id.starts_with("blank") {
            non_blank_pages.push((idx, page_id.clone(), img_paths[idx].clone()));
        }
    }
    let part1_ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!(
        "\n=== M3 Orient Part 1: 53 Benchmark Pages ({part1_ms:.1} ms total) ===\n\
         Turn exact match:        {turn_exact}/{} ({:.2}%)\n\
         Final skew within 0.1°:  {skew_exact_01}/{} ({:.2}%)\n\
         Max initial skew diff:   {max_init_skew_diff:.4}°\n\
         Max final skew diff:     {max_final_skew_diff:.4}°\n\
         Max orient_probs diff:   {max_prob_diff:.6}",
        page_ids.len(),
        100.0 * turn_exact as f64 / page_ids.len() as f64,
        page_ids.len(),
        100.0 * skew_exact_01 as f64 / page_ids.len() as f64,
    );
    if !skew_mismatches.is_empty() {
        println!("Skew diffs > 0.1°:");
        for m in &skew_mismatches {
            println!("  {m}");
        }
    }

    assert_eq!(
        turn_exact,
        page_ids.len(),
        "turn prediction mismatch on upright benchmark pages"
    );
    assert!(
        max_final_skew_diff <= DESKEW_MIN,
        "max final skew diff {max_final_skew_diff:.4}° exceeded {DESKEW_MIN}°"
    );

    // Part 2: M3 Gate — rotate every non-blank test page by 90°, 180°, 270° CCW
    // and verify Rust corrects every page that Python corrects.
    let py_inputs: Vec<(String, PathBuf)> = non_blank_pages
        .iter()
        .map(|(_, id, path)| (id.clone(), path.clone()))
        .collect();
    let t_py = Instant::now();
    let py_rot_results =
        run_python_rotated_orient(&python, &model_dir, &py_inputs).expect("python rotated orient");
    let py_ms = t_py.elapsed().as_secs_f64() * 1000.0;

    let t_rs = Instant::now();
    let mut by_angle_total = [0usize; 3]; // 90, 180, 270
    let mut by_angle_py_correct = [0usize; 3];
    let mut by_angle_rs_correct = [0usize; 3];
    let mut by_angle_rs_matches_py_correct = [0usize; 3];
    let mut by_angle_exact_match_py = [0usize; 3];
    let mut missed_py_correct = Vec::new();

    for (entry_idx, &(img_idx, ref page_id, _)) in non_blank_pages.iter().enumerate() {
        let orig = &images[img_idx];
        for (a_idx, rot_k) in [1_u8, 2_u8, 3_u8].into_iter().enumerate() {
            let py_res = &py_rot_results[entry_idx * 3 + a_idx];
            assert_eq!(&py_res.page_id, page_id);
            assert_eq!(py_res.rot_deg, 90 * u16::from(rot_k));

            let rotated = orig.rot90(rot_k).expect("rot90");
            let rs_res = upright(&runner, &rotated, &opts, None).expect("rust upright rotated");

            let py_ok = py_res.chosen_k == rot_k;
            let rs_ok = rs_res.quarter_turns == rot_k;

            by_angle_total[a_idx] += 1;
            if py_ok {
                by_angle_py_correct[a_idx] += 1;
                if rs_ok {
                    by_angle_rs_matches_py_correct[a_idx] += 1;
                } else {
                    missed_py_correct.push(format!(
                        "{page_id} @ {}°: python k={} (rot={}°, skew={:.2}°), rust k={} (rot={}°, skew={:.2}°)",
                        py_res.rot_deg,
                        py_res.chosen_k,
                        py_res.final_rotation_deg,
                        py_res.final_skew_deg,
                        rs_res.quarter_turns,
                        rs_res.rotation_deg,
                        rs_res.skew_deg,
                    ));
                }
            }
            if rs_ok {
                by_angle_rs_correct[a_idx] += 1;
            }
            if rs_res.quarter_turns == py_res.chosen_k {
                by_angle_exact_match_py[a_idx] += 1;
            }
        }
    }
    let rs_ms = t_rs.elapsed().as_secs_f64() * 1000.0;

    let total_cases: usize = by_angle_total.iter().sum();
    let total_py_ok: usize = by_angle_py_correct.iter().sum();
    let total_rs_ok: usize = by_angle_rs_correct.iter().sum();
    let total_rs_matches_py_ok: usize = by_angle_rs_matches_py_correct.iter().sum();
    let total_exact: usize = by_angle_exact_match_py.iter().sum();

    println!(
        "\n=== M3 Orient Part 2: {} Non-Blank Pages x 3 Rotations ({total_cases} cases) ===\n\
         Python time: {py_ms:.1} ms | Rust time: {rs_ms:.1} ms\n\
         Angle | Py correct | Rs correct | Rs corrects where Py corrects | Exact k match vs Py\n\
           90° | {:>4}/{:<4}  | {:>4}/{:<4}  | {:>4}/{:<4} ({:>6.2}%)            | {:>4}/{:<4} ({:>6.2}%)\n\
          180° | {:>4}/{:<4}  | {:>4}/{:<4}  | {:>4}/{:<4} ({:>6.2}%)            | {:>4}/{:<4} ({:>6.2}%)\n\
          270° | {:>4}/{:<4}  | {:>4}/{:<4}  | {:>4}/{:<4} ({:>6.2}%)            | {:>4}/{:<4} ({:>6.2}%)\n\
         Total | {:>4}/{:<4}  | {:>4}/{:<4}  | {:>4}/{:<4} ({:>6.2}%)            | {:>4}/{:<4} ({:>6.2}%)",
        non_blank_pages.len(),
        by_angle_py_correct[0],
        by_angle_total[0],
        by_angle_rs_correct[0],
        by_angle_total[0],
        by_angle_rs_matches_py_correct[0],
        by_angle_py_correct[0],
        100.0 * by_angle_rs_matches_py_correct[0] as f64 / by_angle_py_correct[0].max(1) as f64,
        by_angle_exact_match_py[0],
        by_angle_total[0],
        100.0 * by_angle_exact_match_py[0] as f64 / by_angle_total[0].max(1) as f64,
        by_angle_py_correct[1],
        by_angle_total[1],
        by_angle_rs_correct[1],
        by_angle_total[1],
        by_angle_rs_matches_py_correct[1],
        by_angle_py_correct[1],
        100.0 * by_angle_rs_matches_py_correct[1] as f64 / by_angle_py_correct[1].max(1) as f64,
        by_angle_exact_match_py[1],
        by_angle_total[1],
        100.0 * by_angle_exact_match_py[1] as f64 / by_angle_total[1].max(1) as f64,
        by_angle_py_correct[2],
        by_angle_total[2],
        by_angle_rs_correct[2],
        by_angle_total[2],
        by_angle_rs_matches_py_correct[2],
        by_angle_py_correct[2],
        100.0 * by_angle_rs_matches_py_correct[2] as f64 / by_angle_py_correct[2].max(1) as f64,
        by_angle_exact_match_py[2],
        by_angle_total[2],
        100.0 * by_angle_exact_match_py[2] as f64 / by_angle_total[2].max(1) as f64,
        total_py_ok,
        total_cases,
        total_rs_ok,
        total_cases,
        total_rs_matches_py_ok,
        total_py_ok,
        100.0 * total_rs_matches_py_ok as f64 / total_py_ok.max(1) as f64,
        total_exact,
        total_cases,
        100.0 * total_exact as f64 / total_cases.max(1) as f64,
    );

    if !missed_py_correct.is_empty() {
        println!("Cases where Python corrected rotation but Rust did not:");
        for m in &missed_py_correct {
            println!("  {m}");
        }
    }

    assert_eq!(
        total_rs_matches_py_ok,
        total_py_ok,
        "M3 orient gate failed: Rust missed {} of {} rotations corrected by Python",
        total_py_ok - total_rs_matches_py_ok,
        total_py_ok
    );
}
