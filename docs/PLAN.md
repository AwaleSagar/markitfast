# Action Plan: Porting MarkItDown to Rust

## Goal

Build a Rust rewrite of [microsoft/markitdown](https://github.com/microsoft/markitdown) that existing users can switch to by changing one import line, and that is much faster.

**How it differs from what already exists:** firecrawl/anydoc already handles office formats well, so this port competes on three things:
1. **Drop-in Python interface.** `from markitdown import MarkItDown` keeps working as before.
2. **Strong local PDF conversion**, including tables and scanned pages, with no cloud service.
3. **Every markitdown format**, including HTML, images, audio, ZIP, EPUB, Jupyter notebooks and Outlook MSG.

**Size:** about 6,100 lines of Python in markitdown's core. Estimated effort is about 14 person-months for the core, plus extra work for PDF. With 2–3 developers, that is roughly 6 months to version 1.0.

---

## Phase 0: Set up (Week 1)

- [x] Choose a name and licence. Use MIT and keep Microsoft's copyright notice for any code derived from markitdown.
- [x] Create a Cargo workspace with three parts: `core` (the converters), `cli` (command line) and `py` (Python bindings, built with PyO3 and maturin).
- [ ] Set up automated builds and tests on Linux, macOS and Windows, for x86 and ARM. *(CI covers Linux x86_64, macOS ARM64, Windows x86_64, MSRV 1.85, docs, and Python; Linux/Windows ARM release wheel builds remain for Phase 7.)*

## Phase 1: Baseline (Weeks 1–2)

- [x] Collect test documents: markitdown's own test files plus about 500 real-world files of each format. *(64 deterministic synthetic fixtures in `tests/fixtures/` + 19 open-licensed real-world corpus files in `benchmarks/corpus_manifest.json` + pinned upstream `v0.1.10` reference suite in `/tmp/markitfast-upstream-markitdown`.)*
- [x] Run the current Python markitdown on all of them and save the output as the reference ("golden") output.
- [x] Record its speed (milliseconds per page or file) and memory use for each format.
- [x] Write a scorer that compares new output against the reference by text similarity, preserved structure (headings, tables, lists) and speed.

## Phase 2: Core architecture (Weeks 2–3)

- [x] Write a `Converter` trait with two methods, `accepts(stream_info)` and `convert(bytes, options) -> Result<Markdown>`, matching markitdown's converter design.
- [x] Detect file formats from magic bytes and file extensions (e.g. the `infer` crate), with an option to force a format.
- [x] Give the core one shared Markdown writer, for consistent tables, headings, lists and escaping.
- [x] Build in safety limits from the start: maximum input size, maximum ZIP expansion and nesting depth, and timeouts.
- [x] Put the heavy or optional converters behind Cargo feature flags: `pdf`, `audio`, `ocr` and `llm`.

## Phase 3: Port the converters (Weeks 3–16)

Simple formats come first, so there is a working tool early.

| # | Format | Rust approach | Weeks |
|---|---|---|---|
| 1 | Plain text, CSV, JSON, XML, RSS/Atom *(implemented)* | RFC 4180 CSV, `serde_json`, `quick-xml` | 1 |
| 2 | HTML (and Wikipedia pages) *(implemented)* | `scraper` plus our own HTML-to-Markdown converter | 2 |
| 3 | DOCX, PPTX *(implemented)* | `zip` + `quick-xml`, converting the Office XML straight to Markdown | 3 |
| 4 | XLSX, XLS *(implemented)* | `calamine` | 1 |
| 5 | EPUB, Jupyter notebooks (.ipynb), ZIP (recursive) *(implemented)* | `zip`, `serde_json`, reusing the HTML converter | 1 |
| 6 | Outlook MSG *(implemented)* | `cfb` (the compound-file format MSG uses) | 1 |
| 7 | **PDF (the key differentiator)** | `lopdf` / `pdf-extract`, plus our own layout, reading-order and table detection | 4 |
| 8 | Images *(implemented)* | EXIF metadata via `kamadak-exif`; optional AI-written captions over HTTP | 1 |
| 9 | Audio *(implemented)* | Pure-Rust metadata via `lofty`/WAV RIFF; optional transcription hook/HTTP | 1 |
| 10 | Cloud services (Azure Document Intelligence, Content Understanding, YouTube, Bing) *(implemented)* | Pure-Rust HTML/URL parsers and optional HTTP clients | 1 |

- [ ] Before moving on, each converter must reach at least 95% of the reference quality score and at least 10× the speed.

## Phase 4: Python drop-in package (Weeks 12–18)

- [ ] Match markitdown's Python interface exactly: `MarkItDown()`, `.convert()`, `.convert_stream()`, `.convert_local()` and `.convert_uri()`, returning a `DocumentConverterResult` with `.markdown` and `.title`.
- [x] Release the GIL during conversion so Python programs can convert many files in parallel threads.
- [ ] Keep markitdown's plugin system working: discover Python plugins and call them when the Rust core can't handle a format.
- [ ] Copy the command-line options and flags exactly (`-o`, `-x`, `-m`, `--use-plugins`, `-d`).
- [ ] Run markitdown's own test suite against the new package; it must pass unchanged.

## Phase 5: Hardening (Weeks 16–20)

- [ ] Fuzz-test every parser with `cargo-fuzz`, because these files come from untrusted sources.
- [ ] Test against hostile inputs: ZIP bombs, malformed XML and broken PDFs.
- [ ] Keep `unsafe` code out of the core and audit dependencies with `cargo audit` and `cargo deny`.
- [ ] Run memory profiling, and test batch conversion of 10,000+ files.

## Phase 6: Benchmark and publish (Weeks 20–22)

- [ ] Benchmark against markitdown, anydoc, docling and pandoc on a test set **anyone can download and rerun**. anydoc's benchmark files can't be shared, so an open benchmark is an advantage.
- [ ] Include PDF in the benchmark, since competitors leave it out.
- [ ] Time every tool the same way, either all including program startup or all excluding it.

## Phase 7: Release (Weeks 22–24)

- [ ] Publish Python wheels for every platform to PyPI, the Rust crate to crates.io, and binaries via GitHub Releases and Homebrew.
- [ ] Write a migration guide: "change `pip install markitdown` to `pip install <name>`; no code changes."
- [ ] Ship an MCP server, as markitdown does, for AI-agent workflows.
- [ ] Launch with a blog post showing the benchmark results.

---

## Risks

| Risk | Mitigation |
|---|---|
| PDF quality falls short of pdfminer/pdfplumber | Budget 4+ weeks; score against the reference outputs; allow falling back to the Python version |
| markitdown's Python interface changes | Pin to a release; check monthly for interface differences |
| anydoc adds the same features first | Ship the drop-in Python package early, since compatibility is the hardest thing for them to copy |
| Audio and OCR pull in C/C++ libraries | Keep them as optional feature flags so the default build stays pure Rust |

## How success is measured

- **Speed:** at least 20× faster than markitdown on DOCX, PPTX and XLSX, and at least 10× on PDF.
- **Quality:** at least 95% of markitdown's reference score on every format, and better on PDF tables.
- **Compatibility:** 100% of markitdown's test suite passes against the Python package.
- **Adoption:** 1,000 GitHub stars or 10,000 PyPI downloads a month within 3 months of launch.
