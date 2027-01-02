<!-- Generated from README.md by scripts/pypi_readme.py; edit README.md instead. -->
<h1 align="center"><img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/logo.svg" width="36" align="absmiddle" alt=""> markitfast</h1>

<p align="center">
  <strong>Turn PDFs, Office files and web pages into Markdown for LLMs.</strong><br>
  <strong>15–87× faster</strong> than MarkItDown across 12 formats with both Python APIs loaded on Windows 11.<br>
  <a href="https://github.com/AwaleSagar/markitfast#quick-start">Quick start</a> · <a href="https://github.com/AwaleSagar/markitfast#python">Python API</a> · <a href="https://github.com/AwaleSagar/markitfast#benchmarks">Benchmarks</a>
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

Install the Python package or download the standalone binary. Neither needs Rust.

### Python

```sh
python -m venv .venv
source .venv/bin/activate          # Windows: .venv\Scripts\activate
python -m pip install markitfast
```

Prebuilt wheels cover Python 3.10+ on Linux (x86_64 and arm64), macOS and
Windows x64. On other platforms pip builds from source, which needs
[Rust](https://rustup.rs/).

### Standalone binary

Download the archive for your platform from the
[latest release](https://github.com/AwaleSagar/markitfast/releases/latest),
unpack it and move `markitfast` to a folder on your `PATH`.

| Platform | Archive name ends with |
|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl.tar.gz` |
| Linux arm64 | `aarch64-unknown-linux-musl.tar.gz` |
| macOS Apple silicon | `aarch64-apple-darwin.tar.gz` |
| macOS Intel | `x86_64-apple-darwin.tar.gz` |
| Windows x64 | `x86_64-pc-windows-msvc.zip` |

```sh
tar -xzf markitfast-*.tar.gz
sudo mv markitfast-*/markitfast /usr/local/bin/
```

On Windows, unzip the archive and add its folder to your `PATH`. If macOS
blocks the binary, run `xattr -d com.apple.quarantine /usr/local/bin/markitfast`.
The [user guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#prebuilt-binaries-and-wheels) shows how to
verify checksums and build provenance.

### Convert a file

Download the [sample CSV](https://raw.githubusercontent.com/AwaleSagar/markitfast/main/tests/fixtures/people.csv)
and convert it. The Python package runs as `python -m markitfast`; the
`markitfast` command comes with the standalone binary.

```sh
markitfast people.csv              # standalone binary
python -m markitfast people.csv    # Python package
```

```markdown
| name | city |
| --- | --- |
| Ada | London |
| Linus | Helsinki |
```

Add `-o people.md` to write the result to a file. In Python, the API matches
[MarkItDown](https://github.com/microsoft/markitdown), so only the import changes.

```python
from markitfast import MarkItDown

result = MarkItDown().convert("people.csv")
print(result.markdown)
```

[CLI options](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#command-line) · [Migration guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md) · [Build from source](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#build-from-source) · [Rust library](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#rust)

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
| Outlook (`.msg`) | Message headers and body. Cc, Bcc, date, attachment names (hidden ones marked) and Exchange sender addresses with `--email-details`. |
| ZIP | Supported files converted recursively under file headings, subject to [archive limits](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#input-limits). |
| Images | EXIF, XMP and dimensions for JPEG, PNG, GIF, WebP, BMP and TIFF. Optional LLM captions. |
| Audio | Metadata for WAV, MP3, M4A, MP4, FLAC, OGG and AAC. Optional transcription. |
| Web and cloud services | Offline Bing and YouTube HTML extraction. Optional Azure Document Intelligence and Content Understanding clients. |

[MarkItDown parity](https://github.com/AwaleSagar/markitfast/blob/main/docs/PARITY.md) lists how many of MarkItDown's own tests pass for each format.

**Scanned PDFs need OCR.** A PDF that contains only images produces empty
Markdown by default, as in MarkItDown. You can opt in to a warning for such pages
or to OCR. The built-in OCR engine is written in Rust and needs nothing else
installed: use `--ocr=builtin`, or `MarkItDown(ocr="builtin")` in Python (0.2.0 or
later). Tesseract works too. See
[scanned PDFs and OCR](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#scanned-pdfs-and-ocr) and the
[OCR comparison](https://github.com/AwaleSagar/markitfast#ocr-on-scanned-pages). See the
[migration guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md#choose-the-right-entry-point) for PDF
backend selection and optional dependencies.

## Benchmarks

### Baseline

Each comparison runs both tools on the same files and the same machine.

| | Document conversion | OCR on scanned pages |
|---|---|---|
| Baseline | MarkItDown 0.1.10 | Tesseract 5 |
| Inputs | 12 formats, synthetic and public files | 53 simulated scans, English |
| Speed on | Windows 11, Raspberry Pi 5 | Windows 11, Raspberry Pi 5 |
| Details | [Method](https://github.com/AwaleSagar/markitfast#document-conversion) | [OCR benchmarks](https://github.com/AwaleSagar/markitfast/blob/main/docs/ocr/BENCHMARKS.md) |

### Document conversion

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

### OCR on scanned pages

The built-in OCR engine made about 70% fewer word errors than Tesseract on our
simulated scans and read a 53-page PDF 2.3–4.1× faster.

| | markitfast built-in | Tesseract (baseline) |
|---|---:|---:|
| Words wrong | **3.2%** | 11.0% |
| Numbers wrong | **7.6%** | 20.2% |
| 53-page PDF, Windows 11 | **12.1 s** | 50.0 s |
| 53-page PDF, Raspberry Pi 5 | **47.2 s** | 107.7 s |

Of the nine OCR setups we compared, only Myna, a Python engine, made fewer errors
(2.5% of words). The accuracy comes from the
[Indra Tiny](https://huggingface.co/datalab-to/indra-tiny) models; writing the
engine in Rust means it runs without Python, a separate OCR program or a download,
and adds 4.9 MB. On 16 real scans both did much worse:
25.3% of words wrong against Tesseract's 33.4%. Plain `--ocr` still uses Tesseract. See the [full comparison](https://github.com/AwaleSagar/markitfast/blob/main/docs/ocr/BENCHMARKS.md).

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
