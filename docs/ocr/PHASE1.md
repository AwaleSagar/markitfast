# Phase 1: Test Set and Scoring

Phase 1 ports the Phase 0 OCR benchmarking and scoring tooling into the repository,
establishes reproducible baselines for Tesseract and Python Indra Tiny on the 53-page
synthetic/dev corpus, records per-stage Python and OpenCV reference outputs for
Phases 2–3, and proposes 50 openly licensed real scanned pages for owner approval.

## What Was Built

- **Benchmark & scoring suite (`benchmarks/ocr/`):**
  - `score.py` — exact Phase 0 scorer (order-independent multiset word error rate,
    numeric-token error rate, Myers bit-parallel Levenshtein character error rate, and
    blank-page hallucination check). Scoring logic and normalization match Phase 0
    (`score.py` / `score2.py`) without modification.
  - `test_score.py` — 19 unit tests covering normalization, HTML/Markdown stripping,
    Levenshtein edit distance, 2-column reading-order sensitivity, WER, NER, blank
    pages, empty inputs, and punctuation edge cases.
  - `run_engine.py` — unified engine runner supporting `tesseract`, `indra_tiny`
    (offline reference venv: `HF_HUB_OFFLINE=1`, `variant='tiny'`, `mode='ocr'`,
    `furniture=True`), and a `markitfast_builtin` plugin slot for Phases 4–5.
  - `generate_pages.py` — path-parameterized generator for the 53 synthetic/dev pages
    (ported from `make.py` + `real.py` with no hardcoded paths).
  - `generate_manifest.py` & `manifest.json` — full manifest of the 53 synthetic/dev
    pages (50 scored + 3 blank; 24,284 truth words, 2,332 truth numbers, 155,736 truth
    chars) with categories, image dimensions, token counts, and SHA-256 hashes.
  - `record_stage_ref.py` — records per-stage Python Indra Tiny outputs (53 pages:
    orient/deskew, detect boxes/pictures, raw recognize lines, reading order, layout
    blocks, 17 pages with tables, Markdown) and 21 OpenCV 4.14.0 `raster.rs` reference
    cases (`resize_area`, `resize_linear`, `rotate`, `connected_components` 4/8,
    `dilate`, `otsu_threshold_inv`, `integral`) into git-ignored
    `benchmarks/ocr/.stage_ref/`.
  - `README.md` — usage documentation.
- **Public scan proposal (`docs/ocr/SCANS.md`):**
  - 50 openly licensed real scanned pages (`S01`–`S50`) split 30 `dev` / 20 `sealed`
    (kept sealed until Phase 5), spanning all 9 required categories (letters 7, forms 7,
    invoices 5, receipts 3 [reported separately], two-column 7, tables 7, faxes 5,
    rotated/skewed 5, blank/near-blank 4) and 5 Latin-script languages (`en`, `fr`,
    `de`, `es`, `it` + blank), with source URLs, licences, sizes, and rationale.
    Zero scans were downloaded.
- **Repository hygiene (`.gitignore`):**
  - Added `/benchmarks/ocr/.stage_ref/` and `/benchmarks/ocr/.results/`.

## Exact Commands Run

All baseline timings were run sequentially and alone (no concurrent builds).
Independent verification re-ran every command below:

```sh
python3 -m unittest -v benchmarks/ocr/test_score.py
python3 benchmarks/ocr/generate_manifest.py
python3 benchmarks/ocr/run_engine.py --engine tesseract --out benchmarks/ocr/.results/tesseract.json
python3 benchmarks/ocr/run_engine.py --engine indra_tiny --threads 4 --out benchmarks/ocr/.results/indra_tiny.json
python3 benchmarks/ocr/score.py --results benchmarks/ocr/.results/tesseract.json benchmarks/ocr/.results/indra_tiny.json --json-out benchmarks/ocr/.results/baseline_scores.json
python3 benchmarks/ocr/record_stage_ref.py
git check-ignore -v benchmarks/ocr/.stage_ref benchmarks/ocr/.results
```

## M1 Gate Results

| Gate | Measured | Target | Status |
|---|---|---|---|
| Scorer unit tests | 19/19 passed (0.002 s) | All pass | **PASS** |
| Python Indra Tiny (4 threads, 50 scored + 3 blank pages) | **3.24%** words wrong / **7.68%** numbers wrong / 3.67% char err; median **133.0 ms/page**, total **7,349.8 ms**, load **141.3 ms**, max RSS **1,707 MB**; 0 chars on 3 blank pages | 3.2% / 7.7% (±0.2 pt) | **PASS** (+0.04 / −0.02 pt) |
| Tesseract 5.5.5 (50 scored + 3 blank pages) | **10.99%** words wrong / **20.24%** numbers wrong / 8.94% char err; median **310.4 ms/page**, total **26,625.9 ms**, max RSS **85.9 MB**; 0 chars on 3 blank pages | 11.0% / 20.2% (±0.2 pt) | **PASS** (−0.01 / +0.04 pt) |
| Stage references for Phases 2–3 | `benchmarks/ocr/.stage_ref/indra_stages/` (53 pages + `index.json`, `indra_ocr 1.3.1`), `raster/` (21 OpenCV 4.14.0 cases + `manifest.json`), git-ignored | Populated & git-ignored | **PASS** |
| Public scan proposal (`docs/ocr/SCANS.md`) | 50 scans (`S01`–`S50`), 30 dev / 20 sealed, 9 categories, 5 Latin languages, unambiguous open licences, 0 downloads | ~50 scans, all categories, ≥5 langs, 30/20 split, 0 downloads | **PASS** (approval/download/truth **PENDING**) |
| Owner approval, scan download, hand-checked ground truth | Not performed (owner-reserved per `BRIEF.md`) | Owner approves `docs/ocr/SCANS.md`, downloads scans, verifies truth | **PENDING** |

### Per-Category Baseline Breakdown (53-Page Synthetic/Dev Corpus)

Corpus totals: 53 pages (15 `clean`, 15 `poor`, 15 `fax`, 5 `scan`, 3 `blank*`),
24,284 truth words, 2,332 truth numbers, 155,736 truth characters.

| Engine | `clean` (W / N / C / med) | `poor` (W / N / C / med) | `fax` (W / N / C / med) | `scan` (W / N / C / med) | `ALL` (W / N / C / med) | 2-col char err | Blanks (chars) |
|---|---|---|---|---|---|---|---|
| Python Indra Tiny (4 thr) | 1.0% / 2.3% / 3.4% / 170 ms | 2.9% / 6.6% / 3.9% / 157 ms | 5.9% / 14.9% / 4.1% / 168 ms | 1.6% / 0.0% / 0.3% / 69 ms | **3.2%** / **7.7%** / 3.7% / 133 ms | 0.0–1.7% | 0 / 0 / 0 |
| Tesseract 5.5.5 | 1.7% / 3.3% / 3.7% / 561 ms | 11.3% / 25.5% / 7.2% / 333 ms | 20.2% / 32.7% / 16.1% / 435 ms | 8.2% / 12.3% / 7.6% / 145 ms | **11.0%** / **20.2%** / 8.9% / 310 ms | 0.0–4.2% | 0 / 0 / 0 |

*(Independent verification timings shown; initial bench run measured identical accuracy — 3.24%/7.68% and 10.99%/20.24% — with median 138.0 ms/page and 308.5 ms/page.)*

## Unverified / Pending

- **Real scanned corpus (`docs/ocr/SCANS.md`):** owner approval of the 50 proposed
  public scans, downloading those scans, hand-checking their ground-truth text, and
  running baselines on the 30 `dev` real scans (with 20 `sealed` held until Phase 5).
- **Windows and Raspberry Pi 5 timings:** reserved for the project owner in Phase 5.
