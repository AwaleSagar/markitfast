# Roadmap

The goal is a local Rust converter that existing MarkItDown users can adopt
by changing one Python import. Compatibility comes first, followed by speed
and a pure-Rust default build.

Use the [format list](../README.md#supported-formats) to choose an input today.
The [delivery board](BOARD.md) records owners, dependencies, and verification
results. This roadmap describes what each phase delivers.

Follow the [completion plan](COMPLETION_PLAN.md) for the order of work,
current failures, and the checks required before release.

## Release criteria

| Area | Target | How to check |
|---|---|---|
| Compatibility | Match Microsoft MarkItDown v0.1.10 across the Python API and CLI. | Require all 1,366 unchanged upstream cases to pass against markitfast. Report skips as incomplete. |
| Output quality | At least 95% of the reference score for each format. Improve on the reference for PDF tables. | Compare Markdown structure and content. Check PDF table cells and reading order separately. |
| Speed | At least 10× per format, including PDF, and 20× for DOCX, PPTX, and XLSX. | Compare fresh CLI processes separately from repeated Python calls. |
| Default build | A Rust core and CLI without C libraries, Python, or subprocess dependencies. | Inspect the dependency tree and verify the default and optional builds. |
| Reliability | Limit resource use and return clear errors for invalid input. | Run malformed input, archive limit, fuzz, and batch tests. |

A high quality score can hide differences in whitespace, escaping, or
metadata. Check exact output, titles, errors, and options when evaluating
[API compatibility](COMPATIBILITY_SPEC.md).

## Phases 0–2 · Foundation

- [x] **0. Workspace.** Create the core library, CLI, and Python bindings.
  Check stable Rust, Rust 1.89, formatting, lints, documentation, and Python
  builds in [CI](../.github/workflows/ci.yml).
- [x] **1. Reference.** Pin [MarkItDown v0.1.10](../benchmarks/REFERENCE.md),
  generate 64 [synthetic fixtures](../tests/fixtures/NOTICE.md), and record
  19 files in the [open corpus](../benchmarks/corpus_manifest.json).
  Capture reference output, timings, and memory use.
- [x] **2. Core.** Implement format detection, converter dispatch, shared
  Markdown rendering, bounded reads, archive budgets, and timeouts.
  Define Cargo features for PDF, audio, OCR, and language model integrations.

## Phase 3 · Converters

Integration means the converter is registered in the core. The board tracks
quality and performance verification separately.

| Board item | Scope | Implementation |
|---|---|---|
| P3-1 | Text, CSV, JSON, XML, RSS, Atom | Integrated |
| P3-2 | HTML and Wikipedia | Integrated |
| P3-3 | DOCX and PPTX | Integrated |
| P3-4 | XLSX and XLS | Integrated |
| P3-5 | EPUB, Jupyter notebooks, recursive ZIP | Integrated |
| P3-6 | Outlook MSG | Integrated |
| P3-7 | Local PDF text, reading order, tables, and forms | Integrated |
| P3-8 | Image and audio metadata, optional captions, transcription, and OCR | Integrated |
| P3-9 | YouTube, Bing, Azure Document Intelligence and Content Understanding | Integrated |

- [ ] Verify every converter against its reference outputs and performance targets.
- [ ] Evaluate scanned pages separately from PDFs with embedded text.
  The built-in OCR engine (`ocr-builtin`) is built and
  [compared with Tesseract and other engines](ocr/BENCHMARKS.md) on simulated
  scans and on 18 real ones. It misses small print on very large scans, so plain
  `--ocr` stays on Tesseract until that is fixed and the sealed scans pass.
  Keep OCR and audio backends optional to preserve the pure-Rust default.

## Phase 4 · Python and CLI compatibility

- [x] Convert local files and binary streams through the Python wrapper.
  Release the GIL during Rust conversion.
- [ ] Match constructor options, source dispatch, URI and HTTP response handling,
  stream metadata, result properties, and exception types.
- [ ] Check upstream API changes monthly while keeping v0.1.10 as the reference.
- [x] Support converter registration, priority overrides, and Python plugins.
- [ ] Complete the CLI flags, validation, exit codes, and bounded stdin handling.
- [ ] Run the [upstream suite](COMPATIBILITY_SPEC.md#upstream-tests) and
  account for every case, including platform and service requirements.

## Phase 5 · Hardening

- [ ] Extend hostile input coverage to all parsers. Include ZIP bombs, deep
  nesting, malformed XML, corrupt Office archives, and broken PDFs.
- [x] Fuzz detection and parsing with `cargo-fuzz`.
- [x] Audit dependencies with `cargo audit` and `cargo deny`. Check licenses,
  the minimum supported Rust version, and the absence of unsafe core code.
- [x] Profile memory and run a batch of at least 10,000 documents.

## Phase 6 · Benchmarks

- [ ] Expand the real-world corpus toward 500 documents per format.
- [ ] Publish [reproducible comparisons](../benchmarks/README.md) against
  MarkItDown, anydoc, Docling, and Pandoc where each supports the input.
- [ ] Include PDF results, memory usage, failed conversions, and coverage.
  Report startup costs separately from repeated conversion times.

## Phase 7 · Release

- [ ] Test distribution packages across Linux, macOS, and Windows. Complete
  the remaining ARM wheel builds, including Linux and Windows.
- [ ] Publish Python wheels on PyPI, Rust crates on crates.io, and binaries
  through GitHub Releases and Homebrew.
- [x] Document [migration and remaining differences](MIGRATION.md). Add the optional MCP server.
- [ ] Verify the MCP package on all release platforms.
- [ ] Publish launch notes with benchmark methods and results.

The original planning estimate was roughly 24 weeks with two or three
developers. Release readiness depends on the checks above. The adoption
goal is 1,000 GitHub stars or 10,000 monthly PyPI downloads within three
months of launch.
