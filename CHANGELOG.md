# Changelog

All notable changes to markitfast are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/). Until 1.0, minor versions may include
breaking changes.

## [Unreleased]

## [0.3.0] - 2027-01-02

### Added

- Opt-in details for Outlook `.msg` files: `--email-details` in the CLI and
  `ConversionOptions::email_details` in Rust. It adds Cc, Bcc, the date and attachment
  names, marks hidden attachments such as signature logos, and shows Exchange senders by
  SMTP address when the file has one. Default output is unchanged (#24).

### Changed

- **Breaking (Rust):** `ConversionOptions` has the new public field `email_details`. Struct
  literals need it unless they use struct update syntax.
- **CLI:** `-d` and `--use-cu` now fail when the build lacks the `llm` feature and the
  service would have handled the file. Before, the file was converted locally without
  saying so.
- Images in HTML headings and table cells now give their alt text only, as in `markitdown`.
- A truncated EPUB package file is now an error instead of an incomplete book.

### Fixed

- **DOCX:** keep text boxes, Symbol font characters and the links of field codes. Leave out
  tracked deletions, the old copy of tracked moves, old formatting and text hidden by
  vertically merged cells.
- **DOCX equations:** hidden root degrees and limits, underbars, accents, group characters,
  fractions without a bar, limits and powers on function names, and LaTeX special
  characters (#33).
- **Spreadsheets:** 1904 dates, elapsed times and whole numbers in decimal columns. Chart
  sheets are skipped.
- **PPTX:** placeholder order, blank lines and multi-line chart titles. Tab stop
  definitions no longer appear in the text.
- **PDF:** keep consecutive partial numbers apart (#34), keep the tables, lists and headings
  after them intact, rejoin words and ranges split at a hyphen (`GPT-4`, `2010-2012`), and
  keep a wrapped year in its paragraph.
- **HTML:** brackets and backslashes no longer break links and images (#36). Line breaks in
  `pre` blocks, spaces in inline tags, blockquote spacing and code spans are correct, and
  content after self-closing `title`, `script` and `style` tags is kept.
- **Feeds:** self-closing channels, dates of untitled entries and empty XHTML elements.
- **Outlook `.msg`:** ISO-2022-JP HTML bodies, and senders without an address.
- **Encodings:** use the encoding an XML declaration names, read EPUB package files that are
  not UTF-8, and accept Python codec names as charset hints.
- **CLI:** `data:` URIs with a fragment or percent-encoded base64 (#31), `file:` URIs parsed
  like `markitdown`, `filename*` in download headers, and clearer errors for files, unknown
  file types and mistyped `--ocr` backends.

### Performance

- Less repeated work for DOCX lists, XLSX shared strings, PDF forms, notebooks, feeds and
  ANSI `.msg` files.

### Security

- Deeply nested DOCX wrappers can no longer overflow the stack.
- Small files can no longer expand without limit through sparse spreadsheets, repeated
  shared strings, PPTX chart grids, HTML `colspan`, repeated EPUB chapters or repeated DOCX
  relationships.

### Known limitations

- The built-in OCR engine misses small print on very large scans. On 16 real scans it got
  25.3% of words wrong, against 33.4% for Tesseract; see the
  [OCR benchmarks](docs/ocr/BENCHMARKS.md#real-scans-development-pages).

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

[Unreleased]: https://github.com/AwaleSagar/markitfast/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/AwaleSagar/markitfast/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/AwaleSagar/markitfast/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/AwaleSagar/markitfast/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/AwaleSagar/markitfast/releases/tag/v0.0.1
