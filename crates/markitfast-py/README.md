<!-- Generated from README.md by scripts/pypi_readme.py; edit README.md instead. -->
<h1 align="center"><img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/logo.svg" width="36" align="absmiddle" alt=""> markitfast</h1>

<p align="center">
  <strong>Turn PDFs, Office files and web pages into Markdown for LLMs.</strong><br>
  <strong>15–87× faster</strong> than MarkItDown across 12 formats with both Python APIs loaded on Windows 11.<br>
  <a href="https://github.com/AwaleSagar/markitfast#quick-start">Rust CLI quick start</a> · <a href="https://github.com/AwaleSagar/markitfast#python">Python API</a> · <a href="https://github.com/AwaleSagar/markitfast#benchmarks">Benchmarks</a>
</p>

<p align="center">
  Windows 11 CLI · 76–115× across the same 12 formats · mostly Python startup per file<br>
  markitfast <strong>101 PDFs/s</strong> · MarkItDown <strong>0.9 PDFs/s</strong>
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-bars.png"><img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-bars.png" width="720"
    alt="Measured files per second from the Windows 11 CLI with a fresh process per file, higher is better. markitfast converted 101 PDFs, 147 Word files, 140 Excel files or 139 PowerPoint files per second. MarkItDown converted 0.9 PDFs or 1.3 Office files per second."></a>
</p>

<p align="center">
  Projected time for one million PDFs · Windows 11 CLI, fresh process per file<br>
  markitfast <strong>2.7 hours</strong> · MarkItDown <strong>13.1 days</strong>
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-1m-files.png"><img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-1m-files.png" width="720"
    alt="Projected time for one million files from the Windows 11 CLI with a fresh process per file, lower is better. For PDF, Word, Excel and PowerPoint respectively, markitfast would take 2.7, 1.9, 2.0 and 2.0 hours. MarkItDown would take 13.1, 9.1, 8.9 and 9.0 days."></a>
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml"><img src="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="https://pypi.org/project/markitfast/"><img src="https://img.shields.io/pypi/v/markitfast?color=2b2061" alt="PyPI version"></a>
  <a href="https://github.com/AwaleSagar/markitfast/releases/latest"><img src="https://img.shields.io/github/v/release/AwaleSagar/markitfast?color=2b2061" alt="Latest GitHub release"></a>
  <a href="https://github.com/AwaleSagar/markitfast/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-2b2061" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/rust-1.89%2B-e13a01" alt="Rust 1.89 or later">
  <img src="https://img.shields.io/badge/python-3.10%2B-2b2061" alt="Python 3.10 or later">
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast#supported-formats">Supported formats</a> ·
  <a href="https://github.com/AwaleSagar/markitfast#use-it-with-ai-agents-mcp">MCP</a> ·
  <a href="https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md">User guide</a>
</p>

## Quick start

Starting with v0.1.0, every release ships a prebuilt [Python wheel](https://github.com/AwaleSagar/markitfast#python)
and a [CLI archive](https://github.com/AwaleSagar/markitfast/releases/latest)
for each platform below. Neither needs a Rust toolchain.

| Platform | CLI archive | Python wheel (CPython 3.10+) |
|---|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl.tar.gz` (static) | manylinux and musllinux |
| Linux arm64 | `aarch64-unknown-linux-musl.tar.gz` (static) | manylinux and musllinux |
| macOS Apple silicon | `aarch64-apple-darwin.tar.gz` | universal2 |
| macOS Intel | `x86_64-apple-darwin.tar.gz` | universal2 |
| Windows x64 | `x86_64-pc-windows-msvc.zip` | `win_amd64` |

On other platforms, pip builds the source distribution, which needs Rust.

### Command line

Download the archive for your platform and `SHA256SUMS` from the
[latest release](https://github.com/AwaleSagar/markitfast/releases/latest).
Check the checksum, unpack the archive and put `markitfast` (`markitfast.exe`
on Windows) on your `PATH`. For example, on Linux x86_64:

```sh
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf markitfast-0.1.0-x86_64-unknown-linux-musl.tar.gz
```

On macOS, use `shasum -a 256 -c SHA256SUMS --ignore-missing`. Each archive
also carries a signed build provenance attestation, which
`gh attestation verify <archive> --repo AwaleSagar/markitfast` checks.

The pure Rust CLI runs offline by default and [limits input size,
archive expansion and nesting depth](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#input-limits).

Download the [sample CSV](https://github.com/AwaleSagar/markitfast/blob/main/tests/fixtures/people.csv) and convert it to a Markdown table.

```sh
markitfast people.csv
```

```markdown
| name | city |
| --- | --- |
| Ada | London |
| Linus | Helsinki |
```

Use `-o` to save the result to a file.

```sh
markitfast report.docx -o report.md
```

To build from source, install [stable Rust](https://rustup.rs/) 1.89 or later.

```sh
git clone https://github.com/AwaleSagar/markitfast.git
cd markitfast
cargo run --locked -- tests/fixtures/people.csv
```

### Python

Install the [PyPI package](https://pypi.org/project/markitfast/) in a
[Python 3.10+ virtual environment](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#python).

```sh
python -m pip install markitfast
```

pip picks the prebuilt abi3 wheel for your platform, so one wheel covers
every CPython version from 3.10. To install from a source checkout, run
`python -m pip install ./crates/markitfast-py` with Rust installed.

If you already use [MarkItDown](https://github.com/microsoft/markitdown),
change the import and keep the same `convert()` call.

```python
from markitfast import MarkItDown

converter = MarkItDown()
result = converter.convert("people.csv")
print(result.markdown)
```

[CLI options](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#command-line) · [Python migration guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md) · [Rust library examples](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#rust)

## Supported formats

| Input | What you get |
|---|---|
| PDF | Text in reading order, including multiple columns and tables with or without borders. |
| Word (`.docx`) | Document sections and tables. |
| PowerPoint (`.pptx`) | Slide content, tables and speaker notes. |
| Excel (`.xlsx`, `.xls`) | A heading and table for each sheet. |
| CSV | A Markdown table with the first row as the header. |
| HTML, RSS, Atom | Page content or feed entries. Supply the page URL for Wikipedia extraction. |
| Text, Markdown, JSON, JSONL, XML | Normalized whitespace. JSON and generic XML keep their original syntax. |
| EPUB, Jupyter (`.ipynb`) | Chapters in reading order or notebook text and code cells. |
| Outlook (`.msg`) | Message headers and body. |
| ZIP | Supported files converted recursively under file headings, subject to [archive limits](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#input-limits). |
| Images | EXIF, XMP and dimensions for JPEG, PNG, GIF, WebP, BMP and TIFF. Optional LLM captions. |
| Audio | Metadata for WAV, MP3, M4A, MP4, FLAC, OGG and AAC. Optional transcription. |
| Web and cloud services | Offline Bing and YouTube HTML extraction. Optional Azure Document Intelligence and Content Understanding clients. |

[MarkItDown parity](https://github.com/AwaleSagar/markitfast/blob/main/docs/PARITY.md) lists how many of MarkItDown's own tests pass for each format.

**Scanned PDFs need OCR.** A PDF that contains only images produces empty
Markdown by default, as in MarkItDown. Opt in to a warning for such pages or to
Tesseract OCR; see [scanned PDFs and OCR](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#scanned-pdfs-and-ocr). See the
[migration guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md#choose-the-right-entry-point) for PDF
backend selection and optional dependencies.

## Benchmarks

Across the 12 formats in the table below, with both Python converters loaded, markitfast is
**15–87× faster** than MarkItDown on Windows 11 and **33–426×** faster on a
Raspberry Pi 5. This compares the conversion work itself.

The CLI starts a new process for every file. On Windows, MarkItDown’s CLI
averaged 0.76–1.14 s per file for these formats, against 3–73 ms through its
Python API. Most of that time goes to starting Python and importing libraries,
so the larger CLI figures mainly measure startup. The charts above show this
CLI run.

| Speedup over MarkItDown | Windows 11 | Raspberry Pi 5 |
|---|---:|---:|
| Python API · warm | **15–87×** | **33–426×** |
| CLI · fresh process per file, mostly startup | 76–115× | 285–1,314× |

On Windows, peak memory during the Python benchmark was **44 MiB** for
markitfast and **385 MiB** for MarkItDown.

<details>
<summary><strong>Speedups by format and benchmark methodology</strong></summary>

| Format | Windows Python | Windows CLI | Pi 5 Python | Pi 5 CLI |
|---|---:|---:|---:|---:|
| PDF | 87× | 115× | 127× | 575× |
| DOCX | 87× | 115× | 147× | 906× |
| PPTX | 39× | 109× | 73× | 800× |
| XLSX | 53× | 108× | 80× | 858× |
| XLS | 74× | 115× | 281× | 1,186× |
| CSV | 56× | 115× | 391× | 1,290× |
| HTML | 31× | 109× | 68× | 799× |
| RSS | 29× | 94× | 77× | 467× |
| JSON | 49× | 115× | 426× | 1,314× |
| Text | 55× | 111× | 407× | 1,301× |
| EPUB | 33× | 112× | 103× | 974× |
| ZIP | 15× | 76× | 33× | 285× |

- **Hardware.** Windows 11 Pro on a Ryzen 7 7800X3D with 32 GB of RAM and a
  Raspberry Pi 5 with 16 GB running 64-bit Raspberry Pi OS.
- **Inputs.** The Python run timed 29 of the 64 synthetic fixtures and
  [19 public documents](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/corpus_manifest.json). The offline CLI run
  timed 43 files. The table shows 12 formats tested in both modes.
- **Method.** Each file had five warm Python calls and three CLI runs per tool.
  The three files over 500,000 bytes had three Python calls and one CLI run.
  The speedup for each format is the ratio of the tools’ geometric means of
  per-file median times.
- **Charts.** The Windows CLI charts use the geometric mean time per file
  for each format. We divide one second by that time to get files per second.
  The million-file chart multiplies the measured time per file by one million,
  assuming sequential conversions.
- **Versions.** We compared markitfast `370dcdf` with
  [MarkItDown 0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10)
  on December 13, 2026, using Python 3.12 on Windows and 3.13 on the Pi.
  The Python benchmark disabled MarkItDown’s audio transcription and YouTube
  transcripts.

[Timing summary](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/results/speed_summary.json) · [Per-file timings](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/results/timings.csv) · [Apple M5 speed audit](https://github.com/AwaleSagar/markitfast/blob/main/docs/SPEED_AUDIT.md#fresh-same-machine-measurements)

</details>

**Output quality varies by format.** Full MarkItDown compatibility is still
in progress. Review the [quality report](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/REPORT.md) or
[compare your own documents](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/README.md#check-one-document)
before switching a production pipeline.

## Use it with AI agents (MCP)

Install the [MCP](https://modelcontextprotocol.io/) extra and configure your client to launch `markitfast-mcp` over stdio.

```sh
python -m pip install "markitfast[mcp]"
markitfast-mcp
```

The `convert_to_markdown` tool accepts a `file:`, `data:`, `http:` or `https:` URI.
The server has no authentication. Use trusted clients and keep the optional
HTTP transport private. See the [MCP setup guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md#connect-an-mcp-client).

## Contributing

Found a conversion issue? [Open an issue](https://github.com/AwaleSagar/markitfast/issues/new/choose)
with a small, shareable file and the Markdown you expected. Report security
issues [privately](https://github.com/AwaleSagar/markitfast/blob/main/SECURITY.md).

The [release workflow](https://github.com/AwaleSagar/markitfast/actions/workflows/release.yml)
builds the wheels, the sdist and the CLI archives on every run and tests them
on Linux, macOS, Windows and Alpine. A `v*` tag attaches them with `SHA256SUMS` to a draft GitHub
release and, after a maintainer approves, publishes to PyPI through trusted
publishing. To build a wheel locally, run
`maturin build --release --manifest-path crates/markitfast-py/Cargo.toml`.
Maintainers follow the [release checklist](https://github.com/AwaleSagar/markitfast/blob/main/docs/RELEASE_CHECKLIST.md).

[Contributor guide](https://github.com/AwaleSagar/markitfast/blob/main/CONTRIBUTING.md) · [Roadmap](https://github.com/AwaleSagar/markitfast/blob/main/docs/PLAN.md) · [Delivery board](https://github.com/AwaleSagar/markitfast/blob/main/docs/BOARD.md) · [Compatibility goals](https://github.com/AwaleSagar/markitfast/blob/main/docs/COMPATIBILITY_SPEC.md) · [Changelog](https://github.com/AwaleSagar/markitfast/blob/main/CHANGELOG.md)

## License

markitfast is an independent [MIT-licensed](https://github.com/AwaleSagar/markitfast/blob/main/LICENSE) Rust implementation of
[Microsoft MarkItDown](https://github.com/microsoft/markitdown). Parts of the
Python package are adapted from MarkItDown v0.1.10. The original test suite
is included unchanged. Both retain Microsoft’s copyright notice.
See the [third-party notices](https://github.com/AwaleSagar/markitfast/blob/main/THIRD_PARTY_NOTICES.md) for attribution.
markitfast has no affiliation with or endorsement from Microsoft.

---

> ☕ **Don’t buy me a coffee.** One more espresso and I’ll start benchmarking this README.
>
> [⭐ Star markitfast on GitHub](https://github.com/AwaleSagar/markitfast) instead.
> It’s a small way to help the project grow and reach more developers.
