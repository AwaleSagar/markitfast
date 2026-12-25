# Phase 4: Connect and Harden

Phase 4 makes the engine usable from the CLI, Python and Rust, and tests it
against hostile files. It is off by default: `--ocr=builtin` needs a build with
the `ocr-builtin` feature, and plain `--ocr` still runs Tesseract.

## What was built

- **Core:** `BuiltinOcr` in `crates/markitfast-core/src/converters/pdf/builtin_ocr.rs`
  implements `PdfOcrBackend`. It checks the language, decodes the page image within
  the existing limits, and stops at the conversion deadline.
- **CLI, Python and MCP:** `--ocr=builtin`, `ocr="builtin"`, `markitfast-mcp --ocr builtin`.
  Builds without the feature return an error that names it.
- **Fuzzing:** targets `ocr_decode` (JPEG, fax, raw samples) and `ocr_engine` (whole pages).
- **CI:** lint, tests, MSRV, docs and Python tests with the feature on.
- **Licences:** `scripts/third_party_licenses.py` writes the Indra Tiny notice when the
  engine is in the build. An earlier hand edit made its `--check` fail.

Public API additions: the `ocr-builtin` feature, `BuiltinOcr`, and the provided method
`PdfOcrBackend::supports`. Existing backends keep their behaviour.

## Problems found and fixed

| Problem | Fix |
|---|---|
| Group 3 fax without end-of-line codes failed or lost its last row | Own row decoder; resumes after a damaged row |
| CMYK JPEG was rejected | Converted here, using the PDF's `/Decode` polarity |
| Fuzzing: a damaged JPEG panicked inside `zune-jpeg` 0.4, in release builds too | `zune-jpeg` 0.5.19 without its `unsafe` SIMD code; any panic left becomes an error |
| Peak memory 1,084 MB on the test pages | Smaller line batches: 304 MB for the engine alone, 359 MB through the command line |
| Fuzzing: a 510×510 page of thin lines used 1.2 GB | Batches limited by total width, and lines cropped one batch at a time: about 350 MB |
| Fuzzing: a page with 3,345 fake lines used 1.9 GB, because layout compares every pair | Above 1,500 lines, plain text in geometric order; above 1,200 words, tables without the table model: 351 MB |
| Rotation took a third of each page | Candidate angles scored on up to four threads, with a faster pixel path |
| The engine added 6.44 MB, over the 6 MB limit | Only the model operators in use are compiled in: 4.93 MB |

None of these changed the accuracy: 3.20% of words and 7.59% of numbers wrong.

## M4 gate

| Gate | Result | Status |
|---|---|---|
| Project checks on macOS | fmt, clippy (default and OCR), tests (280 default, 383 with OCR), Rust 1.89, docs, licences | **PASS** |
| Windows 11 | 382 tests (one is Unix-only), clippy | **PASS** |
| Linux (Raspberry Pi 5, aarch64) | 383 tests | **PASS** |
| Python package | 60 passed with the engine, 58 passed without (the rest skipped by design) | **PASS** |
| Fuzzing, one hour per target | `ocr_decode`: 45,259,966 inputs in 3,601 s, no crash. `ocr_engine`: 4,479 pages in 3,610 s on two workers, no crash | **PASS** |
| Speed and memory | See [BENCHMARKS.md](BENCHMARKS.md) | **PASS** |

CI on GitHub runs the same checks on Linux x86-64, macOS and Windows.

## Known limits

- JPEG 2000, JBIG2 and two-dimensional Group 3 (`K > 0`) images are skipped with a warning.
  Group 3 streams with `/EncodedByteAlign true` are not handled.
- A page is not interrupted in the middle of a model run, so a timeout can overrun by
  one step.
- Pages with more than 1,500 lines lose headings and tables. The densest test page has
  far fewer, but a very dense newspaper page could reach it.
- Hostile pages can take a few seconds each. Set a conversion timeout for untrusted files.
