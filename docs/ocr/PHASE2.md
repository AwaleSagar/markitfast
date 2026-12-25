# Phase 2: Read Text (`markitfast-ocr`)

Phase 2 introduces the standalone pure-Rust `crates/markitfast-ocr` crate with
embedded Indra Tiny ONNX weights, bounded image decoders, OpenCV-verified
grayscale raster primitives, text-line detection (`det.onnx`), and CTC line
recognition (`rec.onnx`). Default `markitfast-core` and `markitfast-cli` builds
remain unchanged with zero new dependencies.

## What Was Built

- **Workspace crate (`crates/markitfast-ocr/`, `MIT AND Apache-2.0`, Rust 2024, MSRV 1.89):**
  - Pinned `rten = "=0.24.0"` and `rten-tensor = "=0.24.0"` plus 1.89-compatible
    `zune-jpeg = "0.4"` (`0.4.21`) and `fax = "0.2"` (`0.2.7`) in root `Cargo.toml`
    `[workspace.dependencies]`; `default-members` unchanged.
  - `src/error.rs` & `src/lib.rs` — typed `Error` / `Result` (including
    `LimitExceeded`, `InvalidShape`, and `Cancelled`) and crate root exports.
- **Converted Indra Tiny weights (`crates/markitfast-ocr/scripts/convert_models.py` & `weights/`):**
  - Self-contained converter porting Phase 0 blockwise `DequantizeLinear` folding
    and INT4/UINT4/FLOAT16 widening for RTen 0.24.0, extracting `map.json` (973
    compact-class entries) from `rec.onnx`, and recording SHA-256 digests and
    source revision `3ad0f39b22b21028792139f257a80986b51ea51b` in
    `weights/SHA256SUMS.txt`.
  - Total embedded weight + metadata size: **1,600,439 bytes (1.53 MiB)** (well
    under the 6 MB binary-size budget); all 6 ONNX models verified byte-identical
    to Phase 0.
- **Third-party notices:**
  - Updated `THIRD_PARTY_NOTICES.md` and `THIRD_PARTY_LICENSES.txt` with
    Datalab's Apache-2.0 notice for Indra Tiny (`3ad0f39b22b21028792139f257a80986b51ea51b`).
- **Model runner (`src/model.rs`):**
  - Lazy `OnceLock` loading via `include_bytes!`, RTen types hidden behind plain
    Rust structs, configurable thread pool (`ModelRunner::with_threads`), and
    inference wrappers for all 6 models (`det`, `rec`, `orient`, `order`,
    `tsr_split`, `tsr_rel`).
  - Uses the Phase 0 `rec` fast path: requests only `lengths` and `_35a` (973
    scores/step), picks argmax in Rust, maps via `map.json`, and computes softmax
    peak probability on CTC-kept non-blank steps (never requests `ids` or `logits`).
- **Bounded image decoders (`src/decode.rs`):**
  - `DecodeLimits` enforced before any allocation; decoders for JPEG (`zune-jpeg`),
    CCITT fax Group 4 & Group 3 1-D (`fax`), raw 8-bit gray, raw 24-bit RGB, and
    raw 1-bit packed buffers returning `raster::Gray`.
- **OpenCV-verified raster primitives (`src/raster.rs`, `tests/raster_opencv.rs`):**
  - `Gray` image with checked dimensions (`MAX_IMAGE_DIM = 32_768`,
    `MAX_IMAGE_PIXELS = 100_000_000`), `resize_area` (`INTER_AREA`),
    `resize_linear` (`INTER_LINEAR`), `resize_f32_linear`, `rotate` /
    `warp_affine`, `connected_components` (4- and 8-connectivity with stats),
    `dilate`, `erode`, `morph_open`, `otsu_threshold_inv`, and `integral`.
- **Line detector (`src/detect.rs`, `tests/detect_stage.rs`):**
  - Apache-2.0 port of `indra-ocr` 1.3.1 `det_post.py` and `_detect_tiled`:
    1024 px default scaling, 32-px white padding, 4-connected core-map box
    extraction, adaptive higher-resolution pass, overlapping 1024×1024 tiling,
    picture-box extraction, and optional cancel callback.
- **Line recognizer (`src/recognize.rs`, `tests/recognize_stage.rs`, `examples/p2_eval.rs`):**
  - Apache-2.0 port of `indra-ocr` 1.3.1 `rec_preproc.py`, `vocab.py`, and
    `pipeline.py` recognition: 32 px base height × 3-band 96 px context crops,
    width bucketing/batching, CTC greedy decoding, confidence and x-position
    computation, cancel callback between batches, and `p2_eval` benchmark runner.

## Exact Commands Run

All checks and M2 benchmarks were independently executed by the Phase 2 verifier
(with benchmarks run sequentially and alone in `--release` mode):

```sh
shasum -a 256 -c crates/markitfast-ocr/weights/SHA256SUMS.txt
cargo fmt --all -- --check
cargo clippy --locked -j 4 --all-targets --workspace -- -D warnings
cargo test --locked -j 4
cargo test --locked -j 4 -p markitfast-ocr
cargo +1.89 check --locked -j 4 -p markitfast-ocr
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core -p markitfast-ocr

cargo test --release -j 4 -p markitfast-ocr --test raster_opencv -- --nocapture
cargo test --release -j 4 -p markitfast-ocr --test detect_stage m2_detect -- --ignored --nocapture
cargo test --release -j 4 -p markitfast-ocr --test recognize_stage -- --ignored --nocapture
cargo run --release -j 4 -p markitfast-ocr --example p2_eval -- \
  --stage-ref benchmarks/ocr/.stage_ref/indra_stages --threads 4 --out /tmp/v_p2_eval.json
python3 benchmarks/ocr/score.py --results /tmp/v_p2_eval.json
```

## M2 Gate & Verification Results

| Gate / Check | Measured | Target | Status |
|---|---|---|---|
| OpenCV 4.14.0 raster reference (`raster_opencv`, 21 cases) | 17/17 non-linear cases bit-exact (`max_diff=0`, `mae=0.000000`); 4 `resize_linear` cases within `max_diff<=1`, `mae<=0.007` of f32 bilinear (see KleidiCV HAL note below) | Match OpenCV | **PASS** |
| M2 detect line overlap (53 pages, ≥90% IoU vs Python) | **98.546%** (`3,253 / 3,301` lines; 52/53 pages = **99.808%**, 48/53 pages = 100.00%; `rs_boxes=3,299`) | ≥99.0% | **FAIL, accepted by owner** (2026-12-25; see root cause below) |
| M2 recognize on saved Python boxes (53 pages) | **99.9785%** char match (`33` edits / `153,142` chars; `3,276 / 3,301` exact lines = `99.24%`, `max_conf_diff=0.1658`) | Match Python | **PASS** |
| M2 end-to-end WER & NER (`detect` + `recognize` on 53 pages, 4 threads) | **Words wrong 3.3%** (+0.1 pt vs Python 3.2%), **Numbers wrong 7.6%** (−0.1 pt vs Python 7.7%), median **109 ms/page** | ≤+0.3 pt vs Python | **PASS** |
| Blank pages (3 blank pages: `blank`, `blankfax`, `blankpoor`) | **0 lines / 0 chars** on all 3 blank pages | No invented text | **PASS** |
| Weight checksums & embedded size | 9/9 SHA-256 OK (`rev 3ad0f39`); **1.53 MiB** total | <6 MB | **PASS** |
| Code rules audit (`src/*.rs`, `markitfast-core`, `tmp/ocr-ref/`) | 0 `unsafe`/`unwrap`/`expect`/`panic!`/`#[allow]`/unchecked indexing; Apache-2.0 notices present; `_35a` fast path used; `markitfast-core` & `tmp/ocr-ref/` untouched | All rules met | **PASS** |
| `cargo fmt --all -- --check` | Clean | Clean | **PASS** |
| `cargo clippy --locked --all-targets --workspace -- -D warnings` | 0 warnings | 0 warnings | **PASS** |
| `cargo test --locked` (default workspace) | All passed | All pass | **PASS** |
| `cargo test --locked -p markitfast-ocr` (unit + fast integration) | 23/23 lib + 2/2 `raster_opencv` + 4/4 `detect_stage` + 4/4 `recognize_stage` passed (3 heavy 53-page `.stage_ref` benchmarks `#[ignore]`d for `--release -- --ignored`) | All pass | **PASS** |
| `cargo +1.89 check --locked -p markitfast-ocr` | 0 errors/warnings | MSRV 1.89 | **PASS** |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core -p markitfast-ocr` | 0 warnings | 0 warnings | **PASS** |

### Per-Category End-to-End Phase 2 Results (53-Page Corpus, 4 Threads)

| Category | Words Wrong | Numbers Wrong | Median Time |
|---|---:|---:|---:|
| `clean` (15 pages) | 1.2% | 2.1% | 161 ms |
| `poor` (15 pages) | 3.0% | 6.5% | 127 ms |
| `fax` (15 pages) | 6.0% | 14.9% | 162 ms |
| `scan` (5 pages) | 1.4% | 0.0% | 57 ms |
| **ALL (50 scored + 3 blank)** | **3.3%** | **7.6%** | **109 ms** |

*(Note: `p2_eval` reads pre-deskewed/upright orientation parameters from
`benchmarks/ocr/.stage_ref/indra_stages` because `orient.rs` and `layout.rs` are
built in Phase 3. Overall char error is 27.9% solely because 2-column reading
order is not yet applied until Phase 3.)*

### Root Cause Notes

1. **M2 detect line-overlap gate (98.546% vs 99.0% FAIL):**
   42 of the 48 missed boxes occur on a single page, `clean__doc_movie-theate_1`
   (`138/180 = 76.67%`, `py=180 rs=180`). Verified directly in Python ONNX
   Runtime: Python's original `det.onnx` runs 39 convolutions in FP16, yielding
   pass-1 median line height `med_h = 7.528717` (`1024 * 12 / med_h = 1632.15`,
   rounded down to multiple of 32 -> `long_side = 1632`). Because RTen 0.24.0
   requires FP32 weights, our converted `weights/det.onnx` yields
   `med_h = 7.539703` (+0.011 px) even in Python ONNX Runtime
   (`1629.77` -> `long_side = 1600`). At the same `long_side = 1632`,
   `weights/det.onnx` matches original `det.onnx` **180/180 (100.00%)**, and
   Python's own original `det.onnx` at `1600` vs `1632` overlaps only 137/180
   (76.11%). End-to-end Phase 2 WER still passes at +0.1 pt vs Python. The
   `>= 99.0%` assertion in `tests/detect_stage.rs` is left intact and unweakened.
   **Owner decision (2026-12-25):** the 98.546% result is accepted for Phase 2.
   The 99.0% target is unchanged, and the Phase 5 release gate still checks
   accuracy on every page group.
2. **OpenCV 4.14.0 ARM64 `resize_linear` HAL difference:**
   macOS ARM64 OpenCV 4.14.0 dispatches `uint8 INTER_LINEAR` to KleidiCV 26.03,
   which differs from OpenCV's own `INTER_LINEAR_EXACT` and `float32 INTER_LINEAR`
   (including wrapping 8 white border pixels at `x=0` from 254 to 0 on
   `strokes_200x120`). `raster::resize_linear` implements OpenCV's canonical
   11-bit fixed-point algorithm and matches exact f32 bilinear within
   `max_diff <= 1`, `mae <= 0.007`.

## Unverified / Pending

- **Real scanned pages (`docs/ocr/SCANS.md`):** owner-reserved (pending owner
  approval, download, and ground-truth verification).
- **`scripts/third_party_licenses.py`:** update deferred to Phase 4 when
  `ocr-builtin` is wired into `markitfast` / `markitfast-py` release binaries so
  `--check` covers Indra Tiny and the `markitfast-ocr` dependencies.
- **Windows and Raspberry Pi 5 verification:** deferred to Phase 5 (owner-run).
