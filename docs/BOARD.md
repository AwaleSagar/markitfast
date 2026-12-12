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
| `P3-1` | Text, CSV, JSON, XML, RSS/Atom converters | `@conv-web` | `P2-2`..`P2-5`, `P1-2` | Normal, empty, and malformed tests pass; charset handling (UTF-8/UTF-16/Latin-1); >= 95% quality vs golden; >= 10x speed. | `verified` (`#34` on `02af772` from `1a31ef5`; `plain_text.rs`/`csv.rs`/`rss.rs`/`json.rs`/`xml.rs`; 100.0% fixtures, 99.97% upstream RSS, 77–222x CLI; observed diff: CSV trailing `\n` for existing Rust tests, `csv` crate unused) |
| `P3-2` | HTML & Wikipedia converters | `@conv-web` | `P2-2`..`P2-5`, `P1-2` | Semantic HTML-to-Markdown (headings, lists, tables, code, links, images, `keep_data_uris`), script/style stripping, Wikipedia main-content extraction; >= 95% quality; >= 10x speed. | `verified` (`#34` on `02af772` from `1a31ef5`; `html.rs` + `wikipedia.rs`; 100.0% `sample.html`/`rfc8259`/`wikipedia.html`, 99.91% `test_blog.html`, 95.23% `upstream_wikipedia.html`; observed diff: `<noscript>` stripped, nested table pipes escaped) |
| `P3-3` | Office Open XML: DOCX & PPTX converters | `@conv-office` | `P2-2`..`P2-5`, `P1-2` | Direct `zip` + `quick-xml` parsing via bounded `archive.rs`; headings, lists, tables, hyperlinks, alt text, slide order, speaker notes; >= 95% quality; >= 20x speed. | `verified` (`#34` on `02af772` from `bb49916`; `docx.rs` + `pptx.rs`; 100.0% fixtures & upstream docs at 142–159x CLI; observed diff: PPTX chart `\| --- \|`, Python hooks deferred to `P4-2`) |
| `P3-4` | Spreadsheets: XLSX & XLS converters | `@conv-office` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `calamine` parsing of multi-sheet workbooks into GFM tables with sheet headings; bounded memory; >= 95% quality; >= 20x speed. | `verified` (`#34` on `02af772` from `bb49916`; `xlsx.rs`; 97.85% `sample.xlsx` / 100.0% `upstream_test.xlsx` & `xls` at 122–178x CLI; observed diff: GFM `\|` escaping, extends upstream with `.xlsm`/`.xlsb`/`.ods`) |
| `P3-5` | EPUB, Jupyter (`.ipynb`) & recursive ZIP converters | `@conv-containers` | `P3-2`, `P2-2`..`P2-5` | EPUB spine/metadata via HTML converter; IPYNB markdown/code/output cells; recursive ZIP using cumulative `ConversionContext` limits; >= 95% quality; >= 10x speed. | `verified` (`#34` on `02af772` from `9f8beed`+`62acce0`; `epub.rs`/`ipynb.rs`/`zip_archive.rs`; 100.0% live with `HtmlConverter` & `DocxConverter`, 148–180x CLI, duplicate ZIP entries preserved) |
| `P3-6` | Outlook MSG converter | `@conv-containers` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `cfb` parsing of headers (From/To/Cc/Subject/Date), plain/HTML body, attachment listing; >= 95% quality; >= 10x speed. | `verified` (`#34` on `02af772` from `9f8beed`; `msg.rs`; 100.0% exact on `sample.msg`, `sample_ansi.msg`, `upstream_test.msg` at 156x CLI + live `PR_HTML` delegation) |
| `P3-7` | Pure-Rust local PDF converter (`pdf` feature) | `@conv-pdf` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust `lopdf` parsing + text extraction, reading-order/multi-column layout, bordered & borderless table detection, CMap/ToUnicode & encoding support; >= 95% quality and higher table F1 than reference; >= 10x speed. | `verified` (`#41` on `b09ba6c` from `42b7994`; `pdf/{mod,lazy,fonts,content,layout,tables,ocr}.rs`; 100.0% prose/bordered/borderless/mixed-table [vs 0.0% ref]/multicolumn [vs 90.4% ref]/scanned/empty; arXiv Attention `21.1ms`, LoRA `38.9ms`; opt-in `ocr` hook; 0 C/subprocesses; observed diff: `\n\n` page breaks, compact `\| col \|` tables, `REPAIR-2022-INV-001` 2-col spanning header) |
| `P3-8` | Images (EXIF + optional `llm` caption), Audio (metadata + optional `audio` transcription) & `ocr` feature | `@conv-media` | `P2-2`..`P2-5`, `P1-2` | Pure-Rust EXIF metadata via `kamadak-exif` and audio header/tag extraction in default build; optional `llm` HTTP captioning (pure-Rust TLS), `audio` transcription, and `ocr` cleanly feature-gated with `Error::FeatureDisabled` / `MissingDependency`. | `verified` (`#39`/`#41` on `b09ba6c` from `b1baaf6`; `image.rs` + `audio.rs`; 5/5 `JPG_TEST_EXIFTOOL`, 4/4 `MP3_TEST_EXIFTOOL`, 190–220x CLI; observed diff: native pure-Rust EXIF/audio metadata vs 0-byte no-exiftool goldens, malformed media returns `Error::Conversion`) |
| `P3-9` | Cloud/web converters (YouTube, Bing SERP, Azure Document Intelligence, Content Understanding) | `@conv-media` | `P3-2`, `P2-5` | Pure-Rust HTML/URL parsers (Bing SERP, YouTube metadata/transcript hooks) and optional Azure DocInt/CU HTTP clients behind feature flags / Python plugin compatibility. | `verified` (`#39`/`#41` on `b09ba6c` from `b1baaf6`; `services.rs`; 100.0% `bing_serp.html` & `youtube.html`; CU/DocInt opt-in config-gated, not active by default) |

## Phase 4: Python Drop-in Package & CLI Parity (Milestone 5)

| ID | Title | Owner | Dependencies | Acceptance Criteria | Status & Verification Result |
|---|---|---|---|---|---|
| `P4-1` | CLI parity (`crates/markitfast-cli`) | Wave 4 (TBD) | `P3-1`..`P3-9`, `P1-1` | Matches `markitdown` CLI flags (`-o`, `-x`, `-m`, `-c`, `-d`, `-e`, `-p`, `--use-plugins`, `--list-plugins`, `--keep-data-uris`), bounded stdin reading, exit codes, and error reporting. | `ready-for-verify` (hand-rolled argparse-compatible parser; ~60 CLI probes match upstream per independent review; `-p` no-op / `--list-plugins` empty, `http(s)` sources and CU/DocInt calls without `llm` unsupported; open: empty stdin without hint exits 0 (upstream 1), stdin CSV without `-x` not sniffed, Shift-JIS charset detection) |
| `P4-2` | Python drop-in API (`crates/markitfast-py`) | Wave 4 (TBD) | `P3-1`..`P3-9`, `P1-1` | Exact `MarkItDown` signature & methods (`convert`, `convert_local`, `convert_stream`, `convert_uri`, `convert_response`, `register_converter`), `StreamInfo`, `DocumentConverterResult`, exception hierarchy, GIL release during Rust conversion, and `markitdown.plugin` entry-point plugin discovery. | `ready-for-verify` (all 16 exports, signatures match; GIL release verified; Python limits verified; non-seekable reads capped at 512 MiB; open: ZIP/image/audio take a double-dispatch path, only ~1.45x on ZIP) |
| `P4-3` | Upstream MarkItDown pytest suite pass | Wave 4 / `@verifier` | `P4-1`, `P4-2`, `P1-1` | Upstream pinned `microsoft/markitdown` test suite runs against `markitfast` package with all applicable tests passing and any network/credential-gated skips explicitly documented. | `in-progress` (`check.py`: 1127/1366 passed, 218 failed, 5 errors, 16 skipped, 0 missing; ~150 failures patch Python internals such as olefile/mammoth/openpyxl/pdfminer, ~40 Rust converter fidelity, 19 detection/charset) |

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
