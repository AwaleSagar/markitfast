# markitfast Deliverable Board

Shared release-candidate tracker across all phases of [docs/PLAN.md](PLAN.md).
Updated by `@integrator` at each milestone and audited by `@verifier`.

Status legend: `todo` | `in-progress` | `ready-for-verify` | `verified` | `blocked`

---

## Phase 0: Setup & Baseline

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P0-1` | Workspace, MIT license, lints & CI baseline | Existing / `@verifier` | None | Workspace (`core`, `cli`, `py`), Rust 2024, MSRV 1.85, strict lints, `fmt`/`clippy`/`test`/`doc` + Python smoke test pass on clean checkout. | `verified` (`#5` on `3b69959`: fmt/clippy/test 7/7/doc/CLI/Py smoke PASS; 0 crates MSRV > 1.85) |

## Phase 1: Baseline, Reference Spec & Harness (Milestone 1)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P1-1` | Pinned MarkItDown spec (`docs/COMPATIBILITY_SPEC.md`, `benchmarks/REFERENCE.md`) | `@benchmarker` | `P0-1` | Exact pinned PyPI release + upstream SHA recorded; full Python API, CLI flags, exception hierarchy, plugin model, converter priority, and per-format Markdown rules documented. | `verified` (`#9` on `a10a745`: `markitdown[all]==0.1.10` / `06dd724`) |
| `P1-2` | Deterministic fixtures (`tests/fixtures/`) & open corpus manifest (`benchmarks/`) | `@benchmarker` | `P1-1` | `benchmarks/generate_fixtures.py` generates normal, empty, malformed, and limit/edge fixtures for every format with license notices; `benchmarks/fetch_corpus.py` + `corpus_manifest.json` with SHA-256 and licenses. | `verified` (`#9` on `a10a745`: 64 synthetic fixtures + 19/19 corpus SHA-256 verified) |
| `P1-3` | Golden outputs, quality scorer (`benchmarks/score.py`) & benchmark harness (`benchmarks/bench.py`) | `@benchmarker` | `P1-2` | Golden outputs and latency/RSS baseline recorded in `benchmarks/golden/` and `benchmarks/baseline_markitdown.json`; reproducible quality scorer (incl. PDF table cell F1) and fair startup-matched benchmark runner pass smoke run. | `verified` (`#9` on `a10a745`: 57 goldens, baseline JSON/report, `test_harness.py` 5/5 PASS) |

## Phase 2: Core Architecture (Milestone 1)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P2-1` | Deliverable board (`docs/BOARD.md`) & roadmap reconciliation (`docs/PLAN.md`) | `@integrator` | `P0-1` | `docs/PLAN.md` checkboxes reflect actual repo state; `docs/BOARD.md` covers all phases with owners, dependencies, criteria, and verification results. | `verified` (`#9` on `a10a745`) |
| `P2-2` | Resource limits, bounded I/O, timeouts & archive helpers (`limits.rs`, `archive.rs`, `converter.rs`, `lib.rs`) | `@integrator` | `P1-1` | `ConversionOptions` includes `timeout` and MarkItDown compatibility switches; `convert_reader` and `convert_file` enforce `max_input_bytes` while reading (no unbounded allocation); `Error` covers all failure modes; cumulative `ConversionContext` tracks unpacked bytes, nesting depth, and deadline; bounded ZIP helpers in `archive.rs` cap reads via `Read::take`. | `verified` (`#11` on `e4db251`: depth 16 default, non-clamping `ArchiveLimits`, 47 default / 48 `--no-default-features` tests PASS) |
| `P2-3` | Format detection (`detect.rs`) | `@integrator` | `P1-1`, `P2-5` | Magic-byte, ZIP inner-structure (DOCX/PPTX/XLSX/EPUB/ZIP), OLE/CFB inner-stream (MSG/XLS/DOC/PPT), MIME type, and content sniffing (JSON/XML/RSS/Atom/HTML/IPYNB/UTF-8/UTF-16), respecting explicit hints; `PlainTextConverter` stays last. | `verified` (`#9` on `a10a745`: all 19 generated fixtures detected from bytes) |
| `P2-4` | Shared Markdown writer (`markdown.rs`) | `@integrator` | `P1-1` | Unified helpers for headings, GFM tables (pipe/newline escaping), nested ordered/unordered lists, links, images, adaptive code fences, blockquotes, inline escaping, and whitespace/blank-line normalization; unit-tested. | `verified` (`#9` on `a10a745`) |
| `P2-5` | Pure-Rust dependencies, feature flags & interface contract (`Cargo.toml`, `Cargo.lock`) | `@integrator` | `P1-1` | Pure-Rust MIT/Apache-2.0 deps with MSRV <= 1.85 in workspace; `cargo tree` shows zero C `-sys` crates in default features; `pdf`/`audio`/`ocr`/`llm` features build cleanly; all `fmt`/`clippy`/`test`/`doc` checks pass; Wave 2 interface contract posted. | `verified` (`#9` on `a10a745`: 0 C/`-sys` crates in default; 0/223 crates MSRV > 1.85; Python smoke PASS) |

## Phase 3: Converters (Milestones 2–4)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P3-1` | Text, CSV, JSON, XML, RSS/Atom converters | `@conv-web` | `P2-2`..`P2-5`, `P1-2` | Normal, empty, and malformed tests pass; charset handling (UTF-8/UTF-16/Latin-1); >= 95% quality vs golden; >= 10x speed. | `ready-for-verify` (integrated from `1a31ef5` on `main`; `plain_text.rs` ← `_plain_text_converter.py`, `csv.rs` ← `_csv_converter.py`, `rss.rs` ← `_rss_converter.py`, `json.rs`/`xml.rs` raw-text parity; `test_csv`/`test_rss`/`test_module_misc`/`test_module_vectors` stems; 100.0% quality on text/UTF-16/CSV/JSON/XML/RSS/Atom, 99.97% upstream RSS, 74–238x CLI; observed diff: `CsvConverter` preserves trailing `\n` for existing Rust tests, `csv` crate temporarily unused) |
| `P3-2` | HTML & Wikipedia converters | `@conv-web` | `P2-2`..`P2-5`, `P1-2` | Semantic HTML-to-Markdown (headings, lists, tables, code, links, images, `keep_data_uris`), script/style stripping, Wikipedia main-content extraction; >= 95% quality; >= 10x speed. | `ready-for-verify` (integrated from `1a31ef5` on `main`; `html.rs` ← `_html_converter.py` + `_markdownify.py`, `wikipedia.rs` ← `_wikipedia_converter.py`, exporting `convert_html_str`/`convert_html_fragment`; `test_html`/`test_module_vectors` stems; 100.0% `sample.html`/`rfc8259`/`wikipedia.html`, 99.91% `test_blog.html`, 95.23% `upstream_wikipedia.html`; observed diff: `<noscript>` stripped, nested table pipes escaped) |
| `P3-3` | Office Open XML: DOCX & PPTX converters | `@conv-office` | `P2-2`..`P2-5`, `P1-2` | Direct `zip` + `quick-xml` parsing via bounded `archive.rs`; headings, lists, tables, hyperlinks, alt text, slide order, speaker notes; >= 95% quality; >= 20x speed. | `ready-for-verify` (integrated from `bb49916` on `main`; `docx.rs` ← `_docx_converter.py` + `omml.py`/`pre_process.py`, `pptx.rs` ← `_pptx_converter.py`; `test_docx`/`test_pptx`/`test_module_vectors` stems; 100.0% DOCX & PPTX fixtures + upstream docs at 98–117x CLI; observed diff: PPTX chart table uses `\| --- \|`, Python `_image_to_html`/`llm_client` hooks deferred to `P4-2`) |
| `P3-4` | Spreadsheets: XLSX & XLS converters | `@conv-office` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `calamine` parsing of multi-sheet workbooks into GFM tables with sheet headings; bounded memory; >= 95% quality; >= 20x speed. | `ready-for-verify` (integrated from `bb49916` on `main`; `xlsx.rs` ← `_xlsx_converter.py::{XlsxConverter, XlsConverter}`; `test_xlsx`/`test_module_vectors` stems; 97.85% `sample.xlsx` / 100.0% `upstream_test.xlsx` & `xls` at 130–144x CLI; observed diff: escapes literal `\|` in GFM cells, extends upstream with `.xlsm`/`.xlsb`/`.ods`, omits empty pandas table stub) |
| `P3-5` | EPUB, Jupyter (`.ipynb`) & recursive ZIP converters | `@conv-containers` | `P3-2`, `P2-2`..`P2-5` | EPUB spine/metadata via HTML converter; IPYNB markdown/code/output cells; recursive ZIP using cumulative `ConversionContext` limits; >= 95% quality; >= 10x speed. | `ready-for-verify` (integrated `9f8beed` + `62acce0` + Milestone 2 wiring on `main`; `ipynb.rs` ← `_ipynb_converter.py`, `zip_archive.rs` ← `_zip_converter.py`, `epub.rs` ← `_epub_converter.py`; `test_epub`/`test_zip`/`test_module_misc`/`test_module_vectors` stems; live end-to-end with real `HtmlConverter` & `DocxConverter`: 100.0% `sample.epub`, `sample.ipynb`, `sample.zip`, duplicate ZIP entries preserved; observed diff: `ZipConverter` omits 0-byte empty file headings) |
| `P3-6` | Outlook MSG converter | `@conv-containers` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `cfb` parsing of headers (From/To/Cc/Subject/Date), plain/HTML body, attachment listing; >= 95% quality; >= 10x speed. | `ready-for-verify` (integrated `9f8beed` + live `HtmlConverter` `PR_HTML` delegation on `main`; `msg.rs` ← `_outlook_msg_converter.py`; `test_outlook_msg`/`test_module_vectors` stems; 100.0% exact on `sample.msg`, `sample_ansi.msg`, `upstream_test.msg` at 95–116x CLI) |
| `P3-7` | Pure-Rust local PDF converter (`pdf` feature) | Wave 3 (TBD) | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `lopdf` parsing + text extraction, reading-order/multi-column layout, bordered & borderless table detection, CMap/ToUnicode & encoding support; >= 95% quality and higher table F1 than reference; >= 10x speed. | `todo` |
| `P3-8` | Images (EXIF + optional `llm` caption), Audio (metadata + optional `audio` transcription) & `ocr` feature | Wave 3 (TBD) | `P2-2`..`P2-5`, `P1-2` | Pure-Rust EXIF metadata via `kamadak-exif` and audio header/tag extraction in default build; optional `llm` HTTP captioning (pure-Rust TLS), `audio` transcription, and `ocr` cleanly feature-gated with `Error::FeatureDisabled` / `MissingDependency`. | `todo` |
| `P3-9` | Cloud/web converters (YouTube, Bing SERP, Azure Document Intelligence) | Wave 3 (TBD) | `P3-2`, `P2-5` | Pure-Rust HTML/URL parsers (Bing SERP, YouTube metadata/transcript hooks) and optional Azure DocInt HTTP client behind feature flags / Python plugin compatibility. | `todo` |

## Phase 4: Python Drop-in Package & CLI Parity (Milestone 5)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P4-1` | CLI parity (`crates/markitfast-cli`) | Wave 4 (TBD) | `P3-1`..`P3-9`, `P1-1` | Matches `markitdown` CLI flags (`-o`, `-x`, `-m`, `-c`, `-d`, `-e`, `-p`, `--use-plugins`, `--list-plugins`, `--keep-data-uris`), bounded stdin reading, exit codes, and error reporting. | `todo` |
| `P4-2` | Python drop-in API (`crates/markitfast-py`) | Wave 4 (TBD) | `P3-1`..`P3-9`, `P1-1` | Exact `MarkItDown` signature & methods (`convert`, `convert_local`, `convert_stream`, `convert_uri`, `convert_response`, `register_converter`), `StreamInfo`, `DocumentConverterResult`, exception hierarchy, GIL release during Rust conversion, and `markitdown.plugin` entry-point plugin discovery. | `todo` |
| `P4-3` | Upstream MarkItDown pytest suite pass | Wave 4 / `@verifier` | `P4-1`, `P4-2`, `P1-1` | Upstream pinned `microsoft/markitdown` test suite runs against `markitfast` package with all applicable tests passing and any network/credential-gated skips explicitly documented. | `todo` |

## Phase 5: Hardening & Security Audit (Milestone 6)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P5-1` | Hostile input test suite | Wave 5 (TBD) | `P3-1`..`P3-9` | Automated tests verify ZIP bombs, deep nesting, zip-slip paths, malformed XML/HTML/OOXML/CFB/PDF, oversized streams, and timeouts return clean `Error` variants with zero panics or OOMs. | `todo` |
| `P5-2` | Fuzz targets (`fuzz/`) | Wave 5 (TBD) | `P3-1`..`P3-9` | `cargo-fuzz` targets cover `detect` and core parsers; seed corpus and smoke-run verification documented. | `todo` |
| `P5-3` | Security, license, MSRV & batch stress audit | `@verifier` / Wave 5 | `P5-1`, `P5-2` | Zero `unsafe`, zero C `-sys` deps in default features, dependency license/advisory audit clean, MSRV 1.85 builds, 10,000+ document batch stress test shows bounded RSS and zero leaks/panics. | `todo` |

## Phase 6: Benchmarks & Evaluation (Milestone 6)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P6-1` | Full quality & performance benchmark report | `@benchmarker` / `@verifier` | `P1-3`, `P4-2`, `P5-3` | Reproducible benchmark report on open corpus & fixtures covering every format including PDF; >= 95% reference quality, superior PDF table accuracy, >= 10x speedup overall (>= 20x DOCX/PPTX/XLSX), startup-matched timing. | `todo` |

## Phase 7: Release Readiness (Milestone 7)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P7-1` | Migration guide, MCP server, packaging & release docs | Wave 5 / `@integrator` | `P4-3`, `P6-1` | `docs/MIGRATION.md`, updated `README.md` roadmap & benchmark summary, MCP server (`markitfast-mcp` / Python MCP entrypoint matching `markitdown-mcp`), crate/wheel packaging metadata verified dry-run, launch notes ready. | `todo` |
