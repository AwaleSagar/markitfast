# OCR benchmarks

How markitfast's built-in OCR engine compares with Tesseract and seven other
engine setups on the same pages. This page is the source for every OCR figure in the
project's docs; the raw numbers are in
[ocr_comparison.json](../../benchmarks/results/ocr_comparison.json).

**In short:** on 53 simulated scans, the built-in engine got 3.2% of words wrong
against 11.0% for Tesseract, and read a 53-page PDF 4.1× faster on Windows 11 and
2.3× faster on a Raspberry Pi 5. Real scans have not been tested yet.

## Baseline

| | |
|---|---|
| Baseline engine | Tesseract 5.5.5 with its default English settings. Plain `--ocr` runs Tesseract today |
| Pages | 50 pages with known text (24,284 words) and 3 blank pages, English only |
| Page groups | 15 clean, the same 15 as poor scans, the same 15 as faxes, and 5 scan-style pages from MarkItDown's test files |
| Scan damage | Simulated, by [generate_pages.py](../../benchmarks/ocr/generate_pages.py) |
| Words wrong | Words missed or added, whichever is more, as a share of the correct words. Ignores word order |
| Numbers wrong | Share of words containing a digit that were not read exactly |
| Columns in order | Whether two-column pages are read one column at a time |
| Scorer | [score.py](../../benchmarks/ocr/score.py), the same for every engine |
| Measured | 25 December 2026 |

## Comparison

### Quality

All engines ran on an Apple M5. Lower is better.

| Engine | Written in | Words wrong | Numbers wrong | Columns in order |
|---|---|---:|---:|---|
| Myna 1.1.0 | Python | **2.5%** | **5.6%** | Yes |
| **markitfast built-in** | **Rust** | **3.2%** | **7.6%** | **Yes** |
| Indra Tiny (`indra-ocr` 1.3.1) | Python | 3.2% | 7.7% | Yes |
| qppocr 0.5.0, small model | Rust | 4.4% | 10.0% | No |
| Pleias-OCR | Python | 4.8% | 15.9% | Yes |
| RustO 0.4.1, small model | Rust | 6.2% | 12.7% | No |
| qppocr 0.5.0, tiny model | Rust | 8.3% | 14.9% | No |
| RustO 0.4.1, tiny model | Rust | 8.3% | 15.7% | No |
| Tesseract 5.5.5 (baseline) | C++ | 11.0% | 20.2% | Yes |

No engine invented text on the blank pages. "Written in" is the language of the code
around the models; the Python engines run them in ONNX Runtime, which is C++. RustO
ran without its optional layout step.

Words wrong by page group, built-in engine against the baseline:

| Page group | markitfast built-in | Tesseract |
|---|---:|---:|
| Clean | 1.0% | 1.7% |
| Poor scan | 2.8% | 11.3% |
| Fax | 5.8% | 20.2% |
| Scan-style | 1.4% | 8.2% |

### Speed against the baseline

Both engines ran through the same `markitfast` command on the same PDFs, so the
times include startup, PDF reading and image decoding.

| Machine | Test | markitfast built-in | Tesseract | Speedup |
|---|---|---:|---:|---:|
| Windows 11, Ryzen 7 7800X3D | One 53-page PDF | 12.1 s | 50.0 s | **4.1×** |
| | One-page PDF, median | 221 ms | 558 ms | **2.5×** |
| Raspberry Pi 5 | One 53-page PDF | 47.2 s | 107.7 s | **2.3×** |
| | One-page PDF, median | 700 ms | 1,130 ms | **1.6×** |

Windows ran Tesseract 5.4 and the Pi 5.5.0. The accuracy on both machines was
3.2% of words wrong for the built-in engine and 10.9% for Tesseract.

### Speed against every engine

One Apple M5, four threads per engine. "53 pages" is one run over all pages; "one page"
is the median of five pages, each in a new process. Both include startup. Lower is better.

| Engine | Written in | 53 pages | One page | Peak memory |
|---|---|---:|---:|---:|
| Indra Tiny | Python | 8.1–10.2 s | 507 ms | 1,742 MB |
| qppocr, tiny model | Rust | 9.4–9.9 s | 298 ms | 347 MB |
| **markitfast built-in** | Rust | 9.3–10.5 s | 206 ms | 345 MB |
| Myna | Python | 13.7–15.4 s | 1,116 ms | 1,093 MB |
| Pleias-OCR | Python | 21.0–22.5 s | 842 ms | 1,694 MB |
| RustO, tiny model | Rust | 24.0–24.1 s | 550 ms | 827 MB |
| Tesseract (baseline) | C++ | 24.3–24.7 s | 727 ms | 141 MB |
| qppocr, small model | Rust | 49.7–50.2 s | 1,423 ms | 434 MB |
| RustO, small model | Rust | 90.2–91.5 s | 1,840 ms | 1,269 MB |

These are two rounds, taken on battery power and shown as a range, so treat gaps of
less than about 25% as ties. The built-in engine read a PDF; the others read the same pages as PNG
files.

- **Single pages:** the built-in engine had the fastest median of the nine.
- **Long documents:** it was level with Indra Tiny in Python and with qppocr's tiny
  model, which made 2.6 times as many word errors.

## What Rust contributes

**Accuracy comes from the models, not from Rust.** The built-in engine runs the
[Indra Tiny](https://huggingface.co/datalab-to/indra-tiny) models, and its accuracy
matches Indra's own Python version. Writing the engine in Rust changes how it runs:

- **Faster start.** One page took about 0.2 s, against 0.5 s for the same models in
  Python. On long documents the two are level, because the models do most of the work.
- **Nothing to install.** The models and the engine are inside the binary. There is no
  Python, ONNX Runtime, separate program or download.
- **Small.** It adds 4.9 MB to the program.
- **Less memory.** 359 MB at peak for the 53-page PDF on the Apple M5. The Python
  version used 1.7 GB on the same pages.
- **Safer on untrusted files.** Our code has no `unsafe`, checks image sizes before
  allocating memory, and is fuzzed. Its dependencies do contain some `unsafe` code.

## Limits of this comparison

- The pages are English and mostly simulated. The [real-scan set](SCANS.md) is
  proposed but not yet tested, so results on real scans may differ.
- Myna made fewer errors than the built-in engine. We chose Indra Tiny because its
  models could run in pure Rust; Myna's text-reading models did not load.
- Small or damaged receipts are the built-in engine's weakest pages.
- The other engines have features this test does not measure, such as handwriting,
  formulas and non-Latin scripts.

## Reproduce

See [benchmarks/ocr](../../benchmarks/ocr/README.md) for the page generator, runner and
scorer. The runner covers the built-in engine, Tesseract and Indra Tiny. The other
engines were run through small wrappers that are not in this repository.
