# Changelog

All notable changes to markitfast are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/). Until 1.0, minor versions may include
breaking changes.

## [Unreleased]

### Added

- Opt-in Cc, Bcc, date and attachment names for Outlook `.msg` files: `--email-details` in the
  CLI and `ConversionOptions::email_details` in Rust. Default output is unchanged. Rust
  struct literals for `ConversionOptions` need the new field unless they use struct update
  syntax (#24).
- With the same option, Exchange senders show their SMTP address, when the file has one,
  instead of an internal `/O=...` name (#24).
- With the same option, hidden attachments, such as signature logos, are marked `(hidden)` (#24).

### Fixed

- Outlook `.msg` files with an ISO-2022-JP HTML body and no plain-text body now show
  Japanese text instead of raw escape sequences.

## [0.2.0] - 2026-12-25

### Added

- Built-in OCR for scanned PDF pages: `--ocr=builtin`, `ocr="builtin"` in Python and
  `BuiltinOcr` in Rust, behind the new `ocr-builtin` feature. It is pure Rust with its
  models (Indra Tiny, Apache-2.0) embedded, so it needs no program or download. The
  wheels and CLI archives include it, which adds about 5 MB.
  On 53 simulated scans it got 3.2% of words wrong against Tesseract's 11.0%; see the
  [OCR benchmarks](docs/ocr/BENCHMARKS.md).
- `PdfOcrBackend::supports`, a provided method that says which page images a backend can
  read. Existing backends keep their behaviour.

### Changed

- The released CLI archives now accept `--ocr`. Plain `--ocr` runs an installed
  Tesseract; `--ocr=builtin` needs nothing else. OCR still runs only when you ask for it.

### Known limitations

- The built-in engine has not been measured on real scans yet, only on simulated ones.
  It reads printed text in Latin-script languages, not handwriting, formulas or
  JPEG 2000 and JBIG2 images.

### Security

- Ragged tables in HTML, feeds, DOCX, PPTX and PDF can no longer turn a small file into
  gigabytes of padding. A conversion fails with the new `TablePaddingLimitExceeded` error
  after about 8 million padding cells.
- PDF `/ToUnicode` font maps now have a memory limit across the whole document, honour the
  conversion timeout, and ignore destinations longer than the 512 bytes the PDF
  specification allows.

## [0.1.0] - 2026-12-13

### Added

- MCP section in the README, a security policy, a code of conduct, issue templates,
  Dependabot updates, citation metadata and a social preview image.
- Prebuilt CLI binaries and Python wheels (#13). A version tag attaches CLI archives for
  Linux x86_64/arm64, macOS arm64/x86_64 and Windows x64, the wheels, the sdist and
  `SHA256SUMS` to a draft GitHub release with build provenance attestations, and
  publishes abi3 wheels for CPython 3.10+ (including musllinux) to PyPI through trusted
  publishing after a maintainer approves. Manual runs still only build.
- `THIRD_PARTY_LICENSES.txt` with the notices of every crate in the binaries, shipped
  in wheels and CLI archives.
- Public [release checklist](docs/RELEASE_CHECKLIST.md).
- Opt-in reports of scanned PDF pages without a text layer:
  `--warn-scanned-pages` and `--fail-on-scanned-pages` in the CLI,
  `warn_on_scanned_pages` and `ScannedPageWarning` in Python, a warning block in
  MCP, and `DocumentConverterResult::warnings` in Rust (#17).
- OCR for scanned PDF pages: a Tesseract backend (`--ocr`, `ocr="tesseract"`,
  `markitfast-mcp --ocr tesseract`) and a vision-model backend (`--ocr=llm`)
  behind the `ocr` feature (#17).
- [Per-format compatibility results](docs/PARITY.md) for the pinned MarkItDown
  test suite (#12).

### Changed

- The README leads with the warm Python benchmark and separates it from CLI
  timings that include interpreter startup (#14).
- Rust struct literals for `ConversionOptions` and `DocumentConverterResult`
  need the new `warn_on_scanned_pages` and `warnings` fields respectively,
  unless supplied through struct update syntax.
- Use `-o` or `--output` for the output path. The abbreviated `--o` now
  matches multiple options.
- Complete crates.io and PyPI metadata, with a PyPI README that uses absolute links.
- CI tests the Python package on Python 3.10, 3.12 and 3.13, with read-only permissions.

### Fixed

- PDF detection now accepts a UTF-8 BOM and leading whitespace when an input
  has no filename or MIME hint (#11).
- Python URL conversions now use finite timeouts with both Requests and the
  standard library HTTP client. Caller-provided sessions keep their settings (#10).
- Azure analysis now polls until the configured deadline and reports a timeout
  when an operation is still running, instead of failing after 60 polls (#8).

### Security

- The Rust Azure clients require HTTPS, restrict polling to the configured
  endpoint's origin and disable redirects to protect credentials (#9).

## [0.0.1] - 2026-12-13

First release: an early, source-only pre-release with no prebuilt binaries or wheels.

### Added

- Pure-Rust converters for PDF (multi-column layout and bordered/borderless tables),
  Word, PowerPoint, Excel (XLSX and XLS), HTML and Wikipedia, CSV, JSON, XML, RSS/Atom,
  EPUB, Jupyter notebooks, Outlook MSG, ZIP (recursive), and image and audio metadata.
- `markitfast` command-line tool with MarkItDown's flags, stdin input, file URIs and
  opt-in HTTP input.
- Drop-in Python package (`from markitfast import MarkItDown`) with converter hooks,
  plugin dispatch and an MCP server (`markitfast-mcp`, stdio, HTTP and SSE).
- Optional features: `ocr` hook, `llm` image captions and Azure clients, `audio`
  transcription hooks.
- Default limits on input size, archive expansion, nesting depth and conversion time.
- Benchmark harness and reports against MarkItDown 0.1.10; MarkItDown's test suite
  pinned for compatibility checks; fuzz targets for detection and conversion.

### Known limitations

- Against MarkItDown v0.1.10's unchanged test suite, 1,305 of 1,366 cases pass on
  Linux (61 skipped, none failing). The release gate requires all 1,366.
- Output quality is still being matched to MarkItDown; see the
  [benchmark report](benchmarks/REPORT.md).

[Unreleased]: https://github.com/AwaleSagar/markitfast/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/AwaleSagar/markitfast/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/AwaleSagar/markitfast/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/AwaleSagar/markitfast/releases/tag/v0.0.1
