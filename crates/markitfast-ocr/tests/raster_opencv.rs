//! Verification of `markitfast_ocr::raster` against OpenCV 4.14.0 reference outputs
//! (`benchmarks/ocr/.stage_ref/raster/manifest.json`) plus self-contained tests.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use markitfast_ocr::raster::{
    BorderMode, ComponentStat, Connectivity, Gray, resize_f32_linear, rotation_matrix_2d,
};
use serde_json::Value;

#[cfg(test)]
mod helpers {
    use super::*;

    pub fn raster_ref_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("benchmarks")
            .join("ocr")
            .join(".stage_ref")
            .join("raster")
    }

    pub fn as_usize(val: &Value) -> usize {
        usize::try_from(val.as_u64().unwrap()).unwrap()
    }

    pub fn load_u8(dir: &Path, meta: &Value) -> Gray {
        assert_eq!(meta["dtype"].as_str().unwrap(), "uint8");
        let shape = meta["shape"].as_array().unwrap();
        assert_eq!(shape.len(), 2);
        let h = as_usize(&shape[0]);
        let w = as_usize(&shape[1]);
        let file = meta["file"].as_str().unwrap();
        let expected_bytes = as_usize(&meta["bytes"]);
        let bytes =
            fs::read(dir.join(file)).unwrap_or_else(|e| panic!("failed to read {file}: {e}"));
        assert_eq!(bytes.len(), expected_bytes);
        Gray::new(w, h, bytes).expect("valid reference Gray image")
    }

    pub fn load_i32(dir: &Path, meta: &Value) -> Vec<i32> {
        assert_eq!(meta["dtype"].as_str().unwrap(), "int32");
        let file = meta["file"].as_str().unwrap();
        let expected_bytes = as_usize(&meta["bytes"]);
        let bytes =
            fs::read(dir.join(file)).unwrap_or_else(|e| panic!("failed to read {file}: {e}"));
        assert_eq!(bytes.len(), expected_bytes);
        assert!(bytes.len().is_multiple_of(4));
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| i32::from_le_bytes(c))
            .collect()
    }

    pub fn diff_u8(actual: &[u8], expected: &[u8]) -> (u8, f64, usize) {
        assert_eq!(actual.len(), expected.len());
        let mut max_diff = 0_u8;
        let mut sum_diff = 0_u64;
        let mut nonzero = 0_usize;
        for (&a, &e) in actual.iter().zip(expected.iter()) {
            let d = a.abs_diff(e);
            if d > 0 {
                nonzero += 1;
            }
            if d > max_diff {
                max_diff = d;
            }
            sum_diff += u64::from(d);
        }
        let mae = sum_diff as f64 / actual.len().max(1) as f64;
        (max_diff, mae, nonzero)
    }
}

#[test]
fn opencv_reference_all_21_cases() {
    use helpers::{as_usize, diff_u8, load_i32, load_u8, raster_ref_dir};

    let dir = raster_ref_dir();
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        eprintln!(
            "skipping OpenCV reference suite: {} not present (git-ignored dev fixture)",
            manifest_path.display()
        );
        return;
    }

    let raw = fs::read_to_string(&manifest_path).expect("read manifest.json");
    let manifest: Value = serde_json::from_str(&raw).expect("parse manifest.json");
    let opencv_version = manifest["opencv_version"].as_str().unwrap();
    let cases = manifest["cases"].as_array().unwrap();
    assert_eq!(
        cases.len(),
        21,
        "expected all 21 OpenCV {opencv_version} reference cases"
    );

    let mut inputs: HashMap<String, Gray> = HashMap::new();
    for (name, meta) in manifest["inputs"].as_object().unwrap() {
        inputs.insert(name.clone(), load_u8(&dir, meta));
    }

    // Track derived outputs (e.g., integral takes otsu_strokes_200x120 output).
    let mut derived: HashMap<String, Gray> = HashMap::new();

    println!(
        "\nOpenCV {opencv_version} reference comparison ({} cases):",
        cases.len()
    );

    let mut failures: Vec<String> = Vec::new();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let op = case["op"].as_str().unwrap();
        let input_name = case["input"].as_str().unwrap();
        let params = &case["params"];
        let src = inputs
            .get(input_name)
            .or_else(|| derived.get(input_name))
            .unwrap_or_else(|| panic!("missing input {input_name} for {id}"));

        match op {
            "resize_area" => {
                let dst_w = as_usize(&params["dst_w"]);
                let dst_h = as_usize(&params["dst_h"]);
                let expected = load_u8(&dir, &case["output"]);
                let actual = src.resize_area(dst_w, dst_h).unwrap();
                assert_eq!((actual.width(), actual.height()), (dst_w, dst_h));
                let (max_diff, mae, nonzero) = diff_u8(actual.as_slice(), expected.as_slice());
                println!(
                    "  {id:<48} max_diff={max_diff:<3} mae={mae:.6} diff_px={nonzero}/{}",
                    actual.len()
                );
                if max_diff > 1 || mae >= 0.05 {
                    failures.push(format!("{id}: max_diff={max_diff} mae={mae:.6}"));
                }
            }
            "resize_linear" => {
                let dst_w = as_usize(&params["dst_w"]);
                let dst_h = as_usize(&params["dst_h"]);
                let expected = load_u8(&dir, &case["output"]);
                let actual = src.resize_linear(dst_w, dst_h).unwrap();
                assert_eq!((actual.width(), actual.height()), (dst_w, dst_h));

                // Verify against exact f32 bilinear (OpenCV's INTER_LINEAR on float32)
                // independently of OpenCV 4.14.0 ARM64 KleidiCV 26.03 HAL's uint8
                // lower-precision path / border-wrap bug.
                let src_f32: Vec<f32> = src.as_slice().iter().map(|&v| f32::from(v)).collect();
                let exact_f32 =
                    resize_f32_linear(&src_f32, src.width(), src.height(), dst_w, dst_h).unwrap();
                let exact_u8: Vec<u8> = exact_f32
                    .iter()
                    .map(|&v| {
                        let clamped = v.round_ties_even().clamp(0.0, 255.0);
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "clamped to 0.0..=255.0"
                        )]
                        let b = clamped as u8;
                        b
                    })
                    .collect();
                let (ex_max, ex_mae, _ex_nz) = diff_u8(actual.as_slice(), &exact_u8);
                assert!(
                    ex_max <= 1 && ex_mae < 0.06,
                    "{id}: vs exact bilinear max_diff={ex_max} mae={ex_mae:.6}"
                );

                let (max_diff, mae, nonzero) = diff_u8(actual.as_slice(), expected.as_slice());
                println!(
                    "  {id:<48} max_diff={max_diff:<3} mae={mae:.6} diff_px={nonzero}/{} (vs f32-exact: max_diff={ex_max} mae={ex_mae:.6})",
                    actual.len()
                );
                // OpenCV 4.14.0 on macOS ARM64 uses KleidiCV 26.03 HAL for uint8 INTER_LINEAR,
                // which has ~0.25 MAE vs OpenCV's own INTER_LINEAR_EXACT and wraps 8 white
                // border pixels (x=0, value 254) to 0 in resize_linear_06.
                if mae >= 0.30 {
                    failures.push(format!("{id}: max_diff={max_diff} mae={mae:.6}"));
                }
            }
            "rotate" => {
                let degrees = params["degrees"].as_f64().unwrap();
                let border_mode = match params["border_mode"].as_str().unwrap() {
                    "replicate" => BorderMode::Replicate,
                    "constant" => BorderMode::Constant(0),
                    other => panic!("unknown border_mode {other}"),
                };
                // Also verify rotation_matrix_2d matches OpenCV's matrix to 1e-12.
                let cx = params["center"][0].as_f64().unwrap();
                let cy = params["center"][1].as_f64().unwrap();
                let m = rotation_matrix_2d(cx, cy, degrees, 1.0);
                let ref_m = params["matrix"].as_array().unwrap();
                for r in 0..2 {
                    for c in 0..3 {
                        let ref_v = ref_m[r][c].as_f64().unwrap();
                        assert!(
                            (m[r][c] - ref_v).abs() < 1e-12,
                            "{id}: matrix[{r}][{c}] diff {}",
                            (m[r][c] - ref_v).abs()
                        );
                    }
                }

                let expected = load_u8(&dir, &case["output"]);
                let actual = src.rotate(degrees, border_mode).unwrap();
                assert_eq!(
                    (actual.width(), actual.height()),
                    (expected.width(), expected.height())
                );
                let (max_diff, mae, nonzero) = diff_u8(actual.as_slice(), expected.as_slice());
                println!(
                    "  {id:<48} max_diff={max_diff:<3} mae={mae:.6} diff_px={nonzero}/{}",
                    actual.len()
                );
                if max_diff > 1 || mae >= 0.05 {
                    failures.push(format!("{id}: max_diff={max_diff} mae={mae:.6}"));
                }
            }
            "connected_components" => {
                let conn = match params["connectivity"].as_u64().unwrap() {
                    4 => Connectivity::Four,
                    8 => Connectivity::Eight,
                    other => panic!("unexpected connectivity {other}"),
                };
                let cc = src.connected_components(conn).unwrap();
                let exp_n = as_usize(&case["num_labels"]);
                assert_eq!(cc.num_labels, exp_n, "{id}: num_labels mismatch");

                let exp_stats: Vec<ComponentStat> = case["stats"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| {
                        let s = row.as_array().unwrap();
                        ComponentStat {
                            left: as_usize(&s[0]),
                            top: as_usize(&s[1]),
                            width: as_usize(&s[2]),
                            height: as_usize(&s[3]),
                            area: as_usize(&s[4]),
                        }
                    })
                    .collect();
                assert_eq!(cc.stats, exp_stats, "{id}: stats mismatch");

                let exp_labels = load_i32(&dir, &case["labels"]);
                assert_eq!(cc.labels, exp_labels, "{id}: label map mismatch");
                println!(
                    "  {id:<48} max_diff=0   mae=0.000000 (exact, {} labels)",
                    cc.num_labels
                );
            }
            "dilate" => {
                let kw = as_usize(&params["kernel_w"]);
                let kh = as_usize(&params["kernel_h"]);
                let expected = load_u8(&dir, &case["output"]);
                let actual = src.dilate(kw, kh).unwrap();
                let (max_diff, mae, nonzero) = diff_u8(actual.as_slice(), expected.as_slice());
                println!(
                    "  {id:<48} max_diff={max_diff:<3} mae={mae:.6} diff_px={nonzero}/{}",
                    actual.len()
                );
                assert_eq!(max_diff, 0, "{id}: expected exact match");
            }
            "otsu_threshold_inv" => {
                let maxval = u8::try_from(params["maxval"].as_u64().unwrap()).unwrap();
                let expected = load_u8(&dir, &case["output"]);
                let exp_thresh_f = case["threshold"].as_f64().unwrap();
                assert!((0.0..=255.0).contains(&exp_thresh_f));
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "OpenCV Otsu threshold for u8 is an exact integer in 0..=255"
                )]
                let exp_thresh = exp_thresh_f as u8;
                let (thresh, actual) = src.otsu_threshold_inv(maxval).unwrap();
                assert_eq!(thresh, exp_thresh, "{id}: threshold mismatch");
                let (max_diff, mae, nonzero) = diff_u8(actual.as_slice(), expected.as_slice());
                println!(
                    "  {id:<48} max_diff={max_diff:<3} mae={mae:.6} diff_px={nonzero}/{} (thresh={thresh})",
                    actual.len()
                );
                assert_eq!(max_diff, 0, "{id}: expected exact match");
                derived.insert(id.to_owned(), actual);
            }
            "integral" => {
                let expected = load_i32(&dir, &case["output"]);
                let ii = src.integral().unwrap();
                assert_eq!(ii.data, expected, "{id}: integral image mismatch");
                println!(
                    "  {id:<48} max_diff=0   mae=0.000000 (exact, {}x{})",
                    ii.width, ii.height
                );
            }
            other => panic!("unhandled op {other}"),
        }
    }
    assert!(
        failures.is_empty(),
        "OpenCV reference mismatches:\n{}",
        failures.join("\n")
    );
}

#[test]
fn self_contained_raster_pipeline_checks() {
    // Deterministic 32x24 gradient image so CI always exercises every operation
    // even when .stage_ref is absent.
    let mut data = Vec::with_capacity(32 * 24);
    for y in 0..24_u8 {
        for x in 0..32_u8 {
            data.push(x.wrapping_mul(5).wrapping_add(y.wrapping_mul(7)));
        }
    }
    let img = Gray::new(32, 24, data).unwrap();

    // Area downscale (both integer and non-integer) and linear upscale/downscale.
    let area_int = img.resize_area(16, 12).unwrap();
    assert_eq!((area_int.width(), area_int.height()), (16, 12));
    let area_frac = img.resize_area(13, 11).unwrap();
    assert_eq!((area_frac.width(), area_frac.height()), (13, 11));
    let area_up = img.resize_area(50, 40).unwrap();
    assert_eq!((area_up.width(), area_up.height()), (50, 40));

    let lin_up = img.resize_linear(48, 36).unwrap();
    assert_eq!((lin_up.width(), lin_up.height()), (48, 36));
    let lin_down = img.resize_linear(15, 11).unwrap();
    assert_eq!((lin_down.width(), lin_down.height()), (15, 11));

    // Rotate 0 degrees must be exact identity.
    let rot0_rep = img.rotate(0.0, BorderMode::Replicate).unwrap();
    assert_eq!(rot0_rep, img);
    let rot0_const = img.rotate(0.0, BorderMode::Constant(255)).unwrap();
    assert_eq!(rot0_const, img);

    // Small-angle rotation preserves dimensions.
    let rot_pos = img.rotate(2.5, BorderMode::Replicate).unwrap();
    assert_eq!((rot_pos.width(), rot_pos.height()), (32, 24));
    let rot_neg = img.rotate(-3.0, BorderMode::Constant(0)).unwrap();
    assert_eq!((rot_neg.width(), rot_neg.height()), (32, 24));

    // Otsu + dilate + erode + morph_open + connected_components + integral.
    let (_t, bin) = img.otsu_threshold_inv(1).unwrap();
    let dilated = bin.dilate(3, 3).unwrap();
    let opened = dilated.morph_open(3, 1).unwrap();
    let cc4 = opened.connected_components(Connectivity::Four).unwrap();
    let cc8 = opened.connected_components(Connectivity::Eight).unwrap();
    assert!(cc8.num_labels <= cc4.num_labels);

    let ii = bin.integral().unwrap();
    let total_ink: i32 = bin.as_slice().iter().map(|&v| i32::from(v)).sum();
    assert_eq!(ii.sum_rect(0, 0, 32, 24), total_ink);

    // f32 bilinear resize.
    let plane: Vec<f32> = img
        .as_slice()
        .iter()
        .map(|&v| f32::from(v) / 255.0)
        .collect();
    let resized = resize_f32_linear(&plane, 32, 24, 64, 48).unwrap();
    assert_eq!(resized.len(), 64 * 48);
}
