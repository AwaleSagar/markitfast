# markitfast Benchmark Report

- **Captured (UTC):** `2026-12-12T04:08:26.854903+00:00`
- **Platform:** `macOS-27.2.1-arm64-arm-64bit` (`arm64`, 10 CPUs)
- **Pinned Reference:** `markitdown 0.1.10 (Python 3.12.14)`
- **markitfast CLI:** `markitfast 0.0.1`
- **Competitors:** pandoc=`unavailable`, anydoc=`unavailable`, docling=`unavailable`
- **Optional system tools:** exiftool=`unavailable`, ffmpeg=`unavailable`

## Methodology

- **Cold-start CLI (`cli_cold`):** fresh subprocess per conversion, measured with
  `time.perf_counter_ns()` and exact per-process peak RSS via `/usr/bin/time -l`.
- **Warm in-process Python (`py_warm`):** single `MarkItDown()` initialized once
  (MarkItDown init: **33.2 ms**, process peak RSS:
  **423.3 MiB**), 1 warmup + repeated timed calls.
- **Quality:** composite 0–100% score (`benchmarks/score.py`) across normalized text,
  headings, GFM tables, lists, links, and code blocks, plus ground-truth PDF table
  cell F1 and multi-column reading order.

## Pinned MarkItDown v0.1.10 Baseline by Format

| Format | Files | Warm Python Median (ms) | Cold CLI Median (ms) | CLI Peak RSS (MiB) | Speedup Target |
|---|---:|---:|---:|---:|---:|
| `atom` | 1 | 3.33 | 483.3 | 160.2 | 10x |
| `audio` | 1 | 1.77 | — | — | 10x |
| `bing_serp` | 1 | 2.75 | — | — | 10x |
| `csv` | 3 | 2.64 | 487.1 | 159.9 | 10x |
| `docx` | 2 | 14.51 | 495.9 | 162.2 | 20x |
| `epub` | 2 | 4.84 | 479.6 | 159.6 | 10x |
| `html` | 2 | 5.74 | 487.0 | 161.0 | 10x |
| `image` | 3 | 1.73 | 484.3 | 159.7 | 10x |
| `ipynb` | 2 | 3.33 | 478.5 | 159.6 | 10x |
| `json` | 2 | 3.00 | 481.0 | 160.2 | 10x |
| `msg` | 3 | 4.43 | 479.7 | 159.2 | 10x |
| `pdf` | 9 | 23.08 | 513.1 | 394.7 | 10x |
| `pptx` | 2 | 10.25 | 499.7 | 162.2 | 20x |
| `rss` | 2 | 25.21 | 509.1 | 162.8 | 10x |
| `text` | 3 | 2.77 | 596.3 | 160.1 | 10x |
| `wikipedia` | 2 | 50.54 | — | — | 10x |
| `xls` | 2 | 6.20 | 485.8 | 160.5 | 10x |
| `xlsx` | 2 | 7.90 | 487.6 | 161.0 | 20x |
| `xml` | 1 | 2.48 | 477.0 | 159.6 | 10x |
| `youtube` | 1 | 2.81 | — | — | 10x |
| `zip` | 2 | 117.24 | 624.2 | 178.0 | 10x |

## PDF Ground-Truth Baseline (Pinned MarkItDown v0.1.10)

| Fixture | Metric | MarkItDown Score | Details |
|---|---|---:|---|
| `pdf/sample_multicolumn.pdf` | Reading Order | 90.4% | recall=1.0, pairwise_order=0.8077 |
| `pdf/sample_bordered_table.pdf` | Table Accuracy | 100.0% | pos_f1=1.0, content_f1=1.0, detected=1/1 |
| `pdf/sample_borderless_table.pdf` | Table Accuracy | 100.0% | pos_f1=1.0, content_f1=1.0, detected=1/1 |
| `pdf/sample_mixed_prose_table.pdf` | Table Accuracy | 0.0% | pos_f1=0.0, content_f1=0.0, detected=0/1 |

## markitfast vs Pinned MarkItDown Comparison

| Format | Files OK | markitfast CLI (ms) | CLI Peak RSS (MiB) | CLI Speedup | Quality (%) | Status |
|---|---:|---:|---:|---:|---:|---|
| `atom` | 0/1 | — | — | — | — | PENDING |
| `csv` | 3/3 | 4.07 | 2.4 | 120.5x | 99.0% | PASS |
| `docx` | 0/2 | — | — | — | — | PENDING |
| `epub` | 0/2 | — | — | — | — | PENDING |
| `html` | 0/2 | — | — | — | — | PENDING |
| `image` | 0/3 | — | — | — | — | PENDING |
| `ipynb` | 0/2 | — | — | — | — | PENDING |
| `json` | 2/2 | 3.83 | 2.1 | 125.5x | 100.0% | PASS |
| `msg` | 0/3 | — | — | — | — | PENDING |
| `pdf` | 0/9 | — | — | — | — | PENDING |
| `pptx` | 0/2 | — | — | — | — | PENDING |
| `rss` | 0/2 | — | — | — | — | PENDING |
| `text` | 2/3 | 4.19 | 2.2 | 142.9x | 100.0% | IN PROGRESS |
| `xls` | 0/2 | — | — | — | — | PENDING |
| `xlsx` | 0/2 | — | — | — | — | PENDING |
| `xml` | 0/1 | — | — | — | — | PENDING |
| `zip` | 0/2 | — | — | — | — | PENDING |
