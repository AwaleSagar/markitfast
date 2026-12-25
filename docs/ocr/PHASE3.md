# Phase 3: Layout, Rotation, Tables

Phase 3 completes the pure-Rust pipeline in `crates/markitfast-ocr`: page
orientation and deskew, layout and reading order, table structure, Markdown
output, and an `Engine` that runs all stages from a page image. The default
`markitfast-core` and `markitfast-cli` builds are unchanged.

## What Was Built

- `src/orient.rs` — port of Indra 1.3.1 `estimate_skew`, `read_turn`,
  `read_half_turn`, `upright` (`orient.onnx`, 90/180/270° turns plus deskew).
- `src/layout.rs` — line splitting and tidying, `order.onnx` features and
  thumbnails, block grouping, reading order (top-down and XY-cut), block kinds.
- `src/tables.rs` — `tsr_split` / `tsr_rel` decoding to cells with rowspan and
  colspan, HTML table parsing, and `TableVerifier` (false-table rejection from
  `table_verify.json`).
- `src/markdown.rs` — `page_markdown`: headings, lists, paragraphs, furniture
  (default on), GFM pipe tables, and HTML `<table>` only for merged cells.
- `src/engine.rs` — `Engine`, `Options`, `Page`: decode, orient, detect,
  recognize, layout, tables, verify, Markdown; blank-page fast path; limit checks
  before allocation; cancel callback polled between stages.
- `examples/p3_eval.rs` — end-to-end run on the 53 raw page images (no
  `--stage-ref` shortcuts), JSON output for `benchmarks/ocr/score.py`.
- Tests: `tests/{orient,layout,tables,engine}_stage.rs`. The 53-page gates are
  `#[ignore]`d so `cargo test` stays fast; run them with `--release -- --ignored`.

## Exact Commands Run

```sh
cargo fmt --all -- --check
cargo clippy --locked -j 4 --all-targets --workspace -- -D warnings
cargo test --locked -j 4
cargo test --locked -j 4 -p markitfast-ocr
cargo +1.89 check --locked -j 4 -p markitfast-ocr
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core -p markitfast-ocr

cargo test --release -j 4 -p markitfast-ocr --test orient_stage -- --ignored --nocapture
cargo test --release -j 4 -p markitfast-ocr --test layout_stage -- --ignored --nocapture
cargo test --release -j 4 -p markitfast-ocr --test tables_stage -- --ignored --nocapture
cargo test --release -j 4 -p markitfast-ocr --test engine_stage -- --ignored --nocapture
cargo build --release -j 4 -p markitfast-ocr --example p3_eval
/usr/bin/time -l target/release/examples/p3_eval --threads 4 --out /tmp/v_p3_eval.json
python3 benchmarks/ocr/score.py --results /tmp/v_p3_eval.json
```

## M3 Gate Results

| Gate | Measured | Target | Status |
|---|---|---|---|
| Orient: 53 upright pages vs Python | turn 53/53; final skew within 0.1° 53/53 (max diff 0.0000°) | match | **PASS** |
| Orient: 50 pages × 90/180/270° (150 cases) | corrects where Python corrects 142/142 (100%); exact turn 150/150 | 100% | **PASS** |
| Layout: reading order vs Python (same saved boxes) | **52/53 = 98.11%** | ≥98% | **PASS** |
| Layout: two-column pages | 6/6 in order | 100% | **PASS** |
| Tables: cells (row, col, spans, text), 17 table pages | 1407/1407 = 100% | ≥97% | **PASS** |
| Tables: exact HTML / false-table decisions | 27/27 / 17/17 | match | **PASS** |
| End-to-end 53 pages (4 threads) | words wrong **3.2%**, numbers wrong **7.6%** (Python: 3.2% / 7.7%) | within Python | **PASS** |
| Blank pages | 0 chars on all 3 | no invented text | **PASS** |
| Phase 2 detect line overlap (unchanged) | 98.546% | ≥99.0% | **FAIL** (FP16→FP32 `long_side` 1600 vs 1632 on one page; see PHASE2.md) |
| Peak memory | 1,319 MiB | ≤600 MB (release criterion) | **NOT MET** |

Per category (words / numbers wrong, char error, median time):
`clean` 1.0% / 2.1% / 3.4%, 271 ms; `poor` 2.8% / 6.5% / 3.7%, 214 ms;
`fax` 5.8% / 14.9% / 4.0%, 272 ms; `scan` 1.4% / 0.0% / 0.3%, 142 ms.
Two-column character error: 0.0%, 0.0%, 1.7%, 0.2%, 0.5%, 0.3%.
Median 207 ms per non-blank page; total 11.4 s for 53 pages.

### Notes

- **Reading-order mismatch:** `clean__doc_RECEIPT-2024_1` (108 vs 107 lines): one
  extra split from a small RTen vs ONNX Runtime `rec` difference on a `--` divider.
  Comparing with the raw `.stage_ref` order gives 42/53 in Rust and 43/53 in
  Python itself, because `.stage_ref` rounds boxes to 2 decimals.
- **Memory:** 1,319 MiB was measured with `p3_eval` preloading all 53 decoded
  images, so it overstates the engine's own peak. The 600 MB criterion is not met
  as measured; isolating the engine peak and reducing it is a Phase 4 item.

## Unverified / Pending

- Real public scans (owner-reserved, `docs/ocr/SCANS.md`).
- Windows and Raspberry Pi 5 runs (Phase 5, owner/reviewer).
- Integration into core, CLI and Python, fuzzing, and speed/memory tuning (Phase 4).
