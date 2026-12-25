# OCR benchmark tools

Page generator, engine runner and scorer for markitfast's built-in OCR engine. The
baseline is Tesseract. Results and the comparison with other engines are in
[OCR benchmarks](../../docs/ocr/BENCHMARKS.md).

## Files

| File | Purpose |
|---|---|
| `score.py` | Exact Phase 0 scorer: multiset word error rate, numeric-token error rate, Myers bit-parallel Levenshtein char error rate, and blank-page hallucination check. |
| `test_score.py` | Unit tests for `score.py` (`python3 -m unittest` or `pytest`). |
| `run_engine.py` | Unified runner for `tesseract`, `indra_tiny` (offline reference), and markitfast's own backends (`markitfast_builtin`, `markitfast_tesseract`; `--multipage` adds one PDF of all pages). |
| `generate_pages.py` | Reproducible generator for the 53 synthetic/dev pages (ported from `tmp/ocr-ref/pages/make.py` + `real.py`). |
| `generate_manifest.py` | Builds `manifest.json` with per-page categories, dimensions, token counts, and SHA-256 hashes. |
| `manifest.json` | Manifest of the 53 synthetic/dev pages in `tmp/ocr-ref/pages/{img,truth}`. |
| `record_stage_ref.py` | Records per-stage Python Indra Tiny outputs and OpenCV reference outputs for `raster.rs` into `.stage_ref/` (git-ignored). |

## Quick start

Run scorer unit tests:

```sh
python3 -m unittest benchmarks/ocr/test_score.py
```

Run baseline engines (run timings alone, not alongside builds):

```sh
python3 benchmarks/ocr/run_engine.py --engine tesseract --out benchmarks/ocr/.results/tesseract.json
python3 benchmarks/ocr/run_engine.py --engine indra_tiny --threads 4 --out benchmarks/ocr/.results/indra_tiny.json
cargo build --release --locked --features ocr-builtin
python3 benchmarks/ocr/run_engine.py --engine markitfast_builtin --multipage --out benchmarks/ocr/.results/builtin.json
python3 benchmarks/ocr/score.py --results benchmarks/ocr/.results/tesseract.json benchmarks/ocr/.results/indra_tiny.json
```

Generate stage references for Phases 2–3 (written to git-ignored `benchmarks/ocr/.stage_ref/`):

```sh
python3 benchmarks/ocr/record_stage_ref.py
```
