# markitfast Benchmark Report

- **Captured (UTC):** `2026-12-13T01:20:45.381040+00:00`
- **Platform:** `macOS-27.2.1-arm64-arm-64bit` (`arm64`, 10 CPUs)
- **Pinned Reference:** `markitdown 0.1.10 (Python 3.12.14)`
- **markitfast CLI:** `markitfast 0.0.1`
- **Competitors:** pandoc=`pandoc 3.14`, anydoc=`unavailable`, docling=`unavailable`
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

Timing includes all selected normal files. Quality covers the listed synthetic fixtures.
Each mode must convert every selected file, score every fixture and meet both targets.

Exact matches compare each output with the reference Python Markdown, including whitespace.

| Format | Mode | Files OK | Exact matches | Median (ms) | Peak RSS (MiB) | Speedup | Fixtures scored | Quality | Status |
|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| `atom` | CLI (cold) | 1/1 | 0/1 | 3.595 | 3.5 | 134.43x | 1/1 | 100.00% | PASS |
| `csv` | CLI (cold) | 3/3 | 0/3 | 3.756 | 2.8 | 129.69x | 2/2 | 100.00% | PASS |
| `docx` | CLI (cold) | 2/2 | 0/2 | 3.987 | 3.9 | 124.36x | 1/1 | 100.00% | PASS |
| `epub` | CLI (cold) | 2/2 | 0/2 | 3.990 | 3.9 | 120.19x | 1/1 | 100.00% | PASS |
| `html` | CLI (cold) | 2/2 | 0/2 | 4.183 | 4.0 | 116.42x | 1/1 | 100.00% | PASS |
| `image` | CLI (cold) | 3/3 | 0/3 | 3.885 | 3.5 | 123.25x | 2/2 | 0.00% | FAIL |
| `ipynb` | CLI (cold) | 2/2 | 0/2 | 3.806 | 3.0 | 126.24x | 1/1 | 100.00% | PASS |
| `json` | CLI (cold) | 2/2 | 0/2 | 3.694 | 2.9 | 130.79x | 1/1 | 100.00% | PASS |
| `msg` | CLI (cold) | 3/3 | 0/3 | 3.826 | 3.2 | 125.32x | 2/2 | 100.00% | PASS |
| `pdf` | CLI (cold) | 9/9 | 0/9 | 3.958 | 19.3 | 128.45x | 5/5 | 87.93% | FAIL |
| `pptx` | CLI (cold) | 2/2 | 0/2 | 4.044 | 4.0 | 123.60x | 1/1 | 100.00% | PASS |
| `rss` | CLI (cold) | 2/2 | 0/2 | 5.131 | 6.3 | 103.75x | 1/1 | 100.00% | PASS |
| `text` | CLI (cold) | 3/3 | 0/3 | 3.398 | 2.8 | 176.11x | 2/2 | 100.00% | PASS |
| `xls` | CLI (cold) | 2/2 | 0/2 | 3.680 | 3.3 | 131.99x | 1/1 | 100.00% | PASS |
| `xlsx` | CLI (cold) | 2/2 | 0/2 | 4.019 | 3.7 | 121.35x | 1/1 | 97.85% | PASS |
| `xml` | CLI (cold) | 1/1 | 0/1 | 3.810 | 2.9 | 125.19x | 1/1 | 100.00% | PASS |
| `zip` | CLI (cold) | 2/2 | 0/2 | 9.181 | 11.4 | 81.75x | 1/1 | 88.68% | FAIL |
| `atom` | Python (warm) | 1/1 | 1/1 | 0.025 | — | 133.16x | 1/1 | 100.00% | PASS |
| `audio` | Python (warm) | 1/1 | 0/1 | 0.067 | — | 26.39x | 1/1 | 0.00% | FAIL |
| `bing_serp` | Python (warm) | 1/1 | 1/1 | 0.026 | — | 105.96x | 1/1 | 100.00% | PASS |
| `csv` | Python (warm) | 3/3 | 3/3 | 0.016 | — | 153.94x | 2/2 | 100.00% | PASS |
| `docx` | Python (warm) | 2/2 | 2/2 | 0.122 | — | 127.57x | 1/1 | 100.00% | PASS |
| `epub` | Python (warm) | 2/2 | 2/2 | 0.049 | — | 101.62x | 1/1 | 100.00% | PASS |
| `html` | Python (warm) | 2/2 | 2/2 | 0.154 | — | 54.81x | 1/1 | 100.00% | PASS |
| `image` | Python (warm) | 3/3 | 3/3 | 0.056 | — | 30.61x | 2/2 | 100.00% | PASS |
| `ipynb` | Python (warm) | 2/2 | 2/2 | 0.018 | — | 182.46x | 1/1 | 100.00% | PASS |
| `json` | Python (warm) | 2/2 | 2/2 | 0.018 | — | 177.63x | 1/1 | 100.00% | PASS |
| `msg` | Python (warm) | 3/3 | 3/3 | 0.025 | — | 177.32x | 2/2 | 100.00% | PASS |
| `pdf` | Python (warm) | 9/9 | 0/9 | 0.183 | — | 111.27x | 5/5 | 87.93% | FAIL |
| `pptx` | Python (warm) | 2/2 | 0/2 | 0.154 | — | 73.07x | 1/1 | 100.00% | PASS |
| `rss` | Python (warm) | 2/2 | 1/2 | 1.016 | — | 75.89x | 1/1 | 100.00% | PASS |
| `text` | Python (warm) | 3/3 | 3/3 | 0.018 | — | 139.88x | 2/2 | 100.00% | PASS |
| `wikipedia` | Python (warm) | 2/2 | 0/2 | 2.090 | — | 61.57x | 1/1 | 100.00% | PASS |
| `xls` | Python (warm) | 2/2 | 2/2 | 0.031 | — | 202.13x | 1/1 | 100.00% | PASS |
| `xlsx` | Python (warm) | 2/2 | 1/2 | 0.112 | — | 71.65x | 1/1 | 97.85% | PASS |
| `xml` | Python (warm) | 1/1 | 1/1 | 0.016 | — | 154.69x | 1/1 | 100.00% | PASS |
| `youtube` | Python (warm) | 1/1 | 1/1 | 0.075 | — | 37.43x | 1/1 | 100.00% | PASS |
| `zip` | Python (warm) | 2/2 | 0/2 | 7.654 | — | 36.11x | 1/1 | 88.68% | FAIL |

## Interpreting the December 13 run

The release build used the native PDF backend. The reference timings and
goldens came from the pinned baseline. Each speedup above is the median
of per-file ratios. The CLI converted 43/43 selected inputs and the Python
wheel converted 48/48. Warm Python peak process RSS was 67.34 MiB. These
small samples do not establish a speed guarantee on arbitrary documents.

All 38 format and interface combinations cleared their speed targets.
Six missed the 95% reference quality threshold. The scores remain unchanged.

- The Rust CLI wrote image metadata and Python wrote audio metadata for
  fixtures where the reference produced empty Markdown.
- Both interfaces scored 87.93% on PDF. The mixed prose fixture contains
  a table recovered by Rust and absent from the reference Markdown.
  Independent ground truth scored all three table fixtures at 100% and
  the multi-column fixture at 13/13 phrases in the expected order.
- Both ZIP scores were 88.68%. The reference heading includes an absolute
  checkout path. The same fixture in a different checkout changes that line.

The exact comparison includes trailing newlines. CLI stdout adds a final
newline while the reference is the Python return value. The Python wheel
matched 30 of 48 reference strings byte for byte.

## Pandoc 3.14 comparison

Cold CLI timings use three runs per file and show the median of file medians
in milliseconds. Pandoc used `-t gfm`. The timing columns include only files
both tools converted. Pandoc rejected `csv/sample.csv` at line 3.
These timings do not measure output equivalence.

| Format | markitfast OK | Pandoc OK | markitfast ms | Pandoc ms |
|---|---:|---:|---:|---:|
| CSV | 3/3 | 2/3 | 3.724 | 35.687 |
| DOCX | 2/2 | 2/2 | 3.987 | 35.177 |
| EPUB | 2/2 | 2/2 | 3.990 | 28.565 |
| HTML | 2/2 | 2/2 | 4.183 | 43.359 |
| IPYNB | 2/2 | 2/2 | 3.806 | 28.913 |

See [raw results](latest_report.json) for individual measurements and errors.
Executable paths are reduced to file names to keep workstation paths private.
[Reproduction instructions](README.md) cover both interfaces and the batch test.
