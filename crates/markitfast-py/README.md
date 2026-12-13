<!-- Generated from README.md by scripts/pypi_readme.py; edit README.md instead. -->
<p align="center">
  <img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/logo.svg" width="88" alt="">
</p>

<h1 align="center">markitfast</h1>

<p align="center">
  <strong>Convert documents to Markdown for LLMs, 15–115× faster than MarkItDown.</strong><br>
  A Rust rewrite of <a href="https://github.com/microsoft/markitdown">Microsoft MarkItDown</a>: a single-binary CLI, a drop-in Python package, an MCP server, and a Rust library.
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml"><img src="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="https://github.com/AwaleSagar/markitfast/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-2b2061" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/rust-1.89%2B-e13a01" alt="Rust 1.89 or later">
  <img src="https://img.shields.io/badge/python-3.10%2B-2b2061" alt="Python 3.10 or later">
  <img src="https://img.shields.io/badge/status-early%20development-e1ab0c" alt="Status: early development">
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast#quick-start">Quick start</a> ·
  <a href="https://github.com/AwaleSagar/markitfast#benchmarks">Benchmarks</a> ·
  <a href="https://github.com/AwaleSagar/markitfast#supported-formats">Formats</a> ·
  <a href="https://github.com/AwaleSagar/markitfast#use-it-with-ai-agents-mcp">MCP</a> ·
  <a href="https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md">Documentation</a>
</p>

## Why markitfast

- **Fast.** 76–115× faster per file than MarkItDown from the command line, and
  15–87× faster through the Python API, using 44 MiB of memory instead of
  385 MiB ([benchmarks](https://github.com/AwaleSagar/markitfast#benchmarks)).
- **Drop-in for Python.** Change one import: `from markitfast import MarkItDown`.
- **One self-contained binary.** Pure Rust by default: no Python, C libraries,
  or subprocesses to install.
- **Built for untrusted files.** The core caps input size, archive expansion,
  and nesting depth by default ([input limits](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#input-limits)).

> [!NOTE]
> markitfast is in active development. All core converters work, including
> pure-Rust PDF layout and table extraction, and full MarkItDown compatibility is
> in progress. The first release, [v0.0.1](https://github.com/AwaleSagar/markitfast/releases/tag/v0.0.1),
> is a source-only pre-release with no prebuilt binaries or wheels, so build from source to try it.

## Benchmarks

When each program starts fresh for every file, the way a script calls a
command-line tool, markitfast converts about 100 files in the time MarkItDown
converts one.

<p align="center">
  <img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-bars.png" width="720"
       alt="Hand-drawn bar chart of files converted per second on a Windows 11 desktop, with each program started fresh for every file. MarkItDown converts about 1 file per second (0.9 for PDF, 1.3 for Word, Excel and PowerPoint). markitfast converts 101 PDF, 147 Word, 140 Excel and 139 PowerPoint files per second, 108 to 115 times faster.">
</p>

Most of that gap is startup. Each MarkItDown run takes 0.76–1.14 s, mostly
starting Python and loading its libraries, while markitfast finishes in 7–12 ms,
most of which is Windows starting the process. Across all 12 tested formats,
markitfast was **76–115× faster** from the command line and **15–87× faster**
through the Python API, where both tools stay loaded between files. With the
Python API, its process peaked at 44 MiB of memory against MarkItDown's 385 MiB.

On a Raspberry Pi 5 the gap is wider still: 285–1,314× from the command line
and 33–426× through the Python API.

### One million files

Projected from the same measurements, converting a million files one after
another takes days with MarkItDown and hours with markitfast.

<p align="center">
  <img src="https://github.com/AwaleSagar/markitfast/raw/main/docs/images/markitfast-vs-markitdown-1m-files.png" width="720"
       alt="Hand-drawn bar chart of the projected time to convert one million files one after another on a Windows 11 desktop. MarkItDown would take 13.1 days for PDF, 9.1 days for Word, 8.9 days for Excel and 9.0 days for PowerPoint. markitfast would take 2.7, 1.9, 2.0 and 2.0 hours, 108 to 115 times faster.">
</p>

The projection multiplies each measured time per file by one million. Running
conversions in parallel would shorten both times; it isn't included here.

<details>
<summary>All speedups, including a Raspberry Pi 5, and how they were measured</summary>

| Format | Windows CLI | Windows Python API | Pi 5 CLI | Pi 5 Python API |
|---|---:|---:|---:|---:|
| ZIP | 76× | 15× | 285× | 33× |
| PDF | 115× | 87× | 575× | 127× |
| RSS | 94× | 29× | 467× | 77× |
| DOCX | 115× | 87× | 906× | 147× |
| PPTX | 109× | 39× | 800× | 73× |
| HTML | 109× | 31× | 799× | 68× |
| XLSX | 108× | 53× | 858× | 80× |
| XLS | 115× | 74× | 1,186× | 281× |
| EPUB | 112× | 33× | 974× | 103× |
| JSON | 115× | 49× | 1,314× | 426× |
| Text | 111× | 55× | 1,301× | 407× |
| CSV | 115× | 56× | 1,290× | 391× |

- **Machines:** Windows 11 Pro on an AMD Ryzen 7 7800X3D with 32 GB, and a
  Raspberry Pi 5 with 16 GB running 64-bit Raspberry Pi OS. Both tools ran on the
  same machine with the same files.
- **Inputs:** 64 synthetic test files and 19 public documents from the
  [benchmark corpus](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/corpus_manifest.json), including two arXiv papers.
- **Modes:** *CLI* starts a new process for every file (3 runs per file).
  *Python API* creates one converter and calls it repeatedly (5 calls per file).
  The three files over 500,000 bytes get 1 CLI run and 3 Python calls.
- **Statistic:** each file's median time. For each format, the charts and table
  use the geometric mean of those medians, and the speedup is the ratio of the two.
- **Versions:** pinned [MarkItDown 0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10) with all extras (Python 3.12 on Windows,
  3.13 on the Pi) against markitfast development build `370dcdf`, measured on 2026-12-13.
- **Not yet equal:** output quality is still being matched to MarkItDown, and the
  benchmark disables MarkItDown's audio transcription and YouTube transcripts.
- **Earlier runs:** on an Apple M5, repeated Python calls converted a generated
  100,000-row CSV in 4.5 ms, about 40× faster than MarkItDown
  ([speed audit](https://github.com/AwaleSagar/markitfast/blob/main/docs/SPEED_AUDIT.md#fresh-same-machine-measurements)).

The numbers are in [speed_summary.json](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/results/speed_summary.json), with every file in [timings.csv](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/results/timings.csv).
To measure your own machine, follow the [benchmark guide](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/README.md).

</details>

## Quick start

Install stable Rust with [rustup](https://rustup.rs/) (minimum Rust 1.89).
From the repository root, convert the included [CSV sample](https://github.com/AwaleSagar/markitfast/blob/main/tests/fixtures/people.csv).

```sh
cargo run --locked -- tests/fixtures/people.csv
```

```markdown
| name | city |
| --- | --- |
| Ada | London |
| Linus | Helsinki |
```

To convert your own document, pass its path. Use `-o` to write the result to a file.

```sh
cargo run --locked -- tests/fixtures/docx/sample.docx -o sample.md
```

From Python, [build the package](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#python) and change one import:

```python
from markitfast import MarkItDown  # was: from markitdown import MarkItDown

result = MarkItDown().convert("tests/fixtures/people.csv")
print(result.markdown)
```

[CLI options](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#command-line) · [Python setup](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#python) · [Rust examples](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#rust)

## Use it with AI agents (MCP)

markitfast includes an [MCP](https://modelcontextprotocol.io/) server, so agents
such as Claude, Cursor or VS Code can turn files into Markdown themselves. Install it
from the repository root and point your MCP client at the `markitfast-mcp` command:

```sh
python -m pip install './crates/markitfast-py[mcp]'
markitfast-mcp            # stdio; add --http for http://127.0.0.1:3001/mcp
```

The server exposes one tool, `convert_to_markdown`, which takes a `file:`, `data:`
or `https:` URI. It has no authentication, so prefer stdio and keep HTTP away from
untrusted clients. See the [MCP setup guide](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md#connect-an-mcp-client).

## Supported formats

| Input | What to expect |
|---|---|
| Text, Markdown, JSON, JSONL, XML | Decoded text with whitespace normalization. JSON and generic XML retain their syntax. |
| CSV | A Markdown table with the first row as the header. |
| HTML, RSS, Atom | Page content or feed entries. Wikipedia article extraction needs the page URL as metadata. |
| Word (`.docx`) and PowerPoint (`.pptx`) | Document sections or slides, including tables and speaker notes where available. |
| Excel (`.xlsx`, `.xls`) | A heading and table for each sheet. |
| EPUB and Jupyter (`.ipynb`) | Chapters in reading order, or notebook text and code cells. |
| Outlook (`.msg`) | Message headers and body. |
| ZIP | Supported files converted recursively under file headings, subject to [archive limits](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md#input-limits). |
| PDF (`.pdf`) | Pure-Rust local text, multi-column reading order, and bordered/borderless table extraction (`pdf` feature, enabled by default), with opt-in OCR hook (`ocr` feature). |
| Images (`.jpg`, `.png`, `.gif`, `.webp`, `.bmp`, `.tiff`) | Native pure-Rust EXIF/XMP/dimension metadata, with optional LLM captions (`llm` feature). |
| Audio (`.wav`, `.mp3`, `.m4a`, `.mp4`, `.flac`, `.ogg`, `.aac`) | Native pure-Rust RIFF/tag metadata, with optional transcription hooks (`audio` feature). |
| Web and cloud services | Offline Bing SERP and YouTube HTML extraction, plus opt-in Azure Document Intelligence and Content Understanding clients (`llm` feature). |

## Roadmap

The next work covers full MarkItDown Python and CLI parity, upstream pytest compatibility, hardening, and benchmarks. Check the [roadmap](https://github.com/AwaleSagar/markitfast/blob/main/docs/PLAN.md) for goals and the [delivery board](https://github.com/AwaleSagar/markitfast/blob/main/docs/BOARD.md) for verification details.

## Project guides

- [Using markitfast](https://github.com/AwaleSagar/markitfast/blob/main/docs/USAGE.md) covers installation, examples, limits, and troubleshooting.
- [Moving from MarkItDown](https://github.com/AwaleSagar/markitfast/blob/main/docs/MIGRATION.md) covers switching imports, CLIs and MCP clients.
- [Changelog](https://github.com/AwaleSagar/markitfast/blob/main/CHANGELOG.md) lists what changed in each release.
- [Contributing](https://github.com/AwaleSagar/markitfast/blob/main/CONTRIBUTING.md) covers development setup, tests, and pull requests.
- [Security policy](https://github.com/AwaleSagar/markitfast/blob/main/SECURITY.md) explains how to report a vulnerability privately.
- [Compatibility specification](https://github.com/AwaleSagar/markitfast/blob/main/docs/COMPATIBILITY_SPEC.md) describes the upstream behavior the port targets.
- [Benchmark guide](https://github.com/AwaleSagar/markitfast/blob/main/benchmarks/README.md) explains how to compare speed and output quality.

## License

[MIT](https://github.com/AwaleSagar/markitfast/blob/main/LICENSE). markitfast is a Rust reimplementation of
[Microsoft MarkItDown](https://github.com/microsoft/markitdown), which is also
MIT-licensed. Parts of the Python package are adapted from MarkItDown v0.1.10,
and its test suite is included unchanged for compatibility checks. Both keep
Microsoft's copyright notice; see
[third-party notices](https://github.com/AwaleSagar/markitfast/blob/main/THIRD_PARTY_NOTICES.md). markitfast is an independent
project, not affiliated with or endorsed by Microsoft.
