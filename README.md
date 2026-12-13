<p align="center">
  <img src="docs/images/logo.svg" width="88" alt="">
</p>

<h1 align="center">markitfast</h1>

<p align="center">
  <strong>Convert documents to Markdown for LLMs, 20 to 100× faster than MarkItDown.</strong><br>
  A Rust rewrite of <a href="https://github.com/microsoft/markitdown">Microsoft MarkItDown</a>: a single-binary CLI, a drop-in Python package, and a Rust library.
</p>

<p align="center">
  <a href="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml"><img src="https://github.com/AwaleSagar/markitfast/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-2b2061" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/rust-1.89%2B-e13a01" alt="Rust 1.89 or later">
  <img src="https://img.shields.io/badge/status-early%20development-e1ab0c" alt="Status: early development">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#supported-formats">Formats</a> ·
  <a href="docs/USAGE.md">Documentation</a>
</p>

## Why markitfast

- **Fast.** 74–111× faster per file than MarkItDown from the command line, and
  21–94× faster through the Python API, using 43 MiB of memory instead of
  385 MiB ([benchmarks](#benchmarks)).
- **Drop-in for Python.** Change one import: `from markitfast import MarkItDown`.
- **One self-contained binary.** Pure Rust by default: no Python, C libraries,
  or subprocesses to install.
- **Built for untrusted files.** The core caps input size, archive expansion,
  and nesting depth by default ([input limits](docs/USAGE.md#input-limits)).

> [!NOTE]
> markitfast is in active development. All core converters work, including
> pure-Rust PDF layout and table extraction, and full MarkItDown compatibility is
> in progress. There are no releases yet, so build from source to try it.

## Benchmarks

When each program starts fresh for every file, the way a script calls a
command-line tool, markitfast converts about 100 files in the time MarkItDown
converts one.

<p align="center">
  <img src="docs/images/markitfast-vs-markitdown-bars.png" width="720"
       alt="Hand-drawn bar chart of files converted per second on a Windows 11 desktop, with each program started fresh for every file. MarkItDown converts about 1 file per second (0.9 for PDF, 1.3 for Word, Excel and PowerPoint). markitfast converts 97 PDF, 137 Word, 138 Excel and 134 PowerPoint files per second, 105 to 111 times faster.">
</p>

Most of that gap is startup. Each MarkItDown run takes 0.75–1.1 s, mostly
starting Python and loading its libraries, while markitfast finishes in 7–13 ms,
most of which is Windows starting the process. Across all 12 tested formats,
markitfast was **74–111× faster** from the command line and **21–94× faster**
through the Python API, where both tools stay loaded between files. With the
Python API, its process peaked at 43 MiB of memory against MarkItDown's 385 MiB.

On a Raspberry Pi 5 the gap is wider still: 295–1,419× from the command line
and 42–479× through the Python API.

### One million files

Projected from the same measurements, converting a million files one after
another takes days with MarkItDown and hours with markitfast.

<p align="center">
  <img src="docs/images/markitfast-vs-markitdown-1m-files.png" width="720"
       alt="Hand-drawn bar chart of the projected time to convert one million files one after another on a Windows 11 desktop. MarkItDown would take 13.2 days for PDF, 9.1 days for Word, 8.9 days for Excel and 9.0 days for PowerPoint. markitfast would take 2.9, 2.0, 2.0 and 2.1 hours, 105 to 111 times faster.">
</p>

The projection multiplies each measured time per file by one million. Running
conversions in parallel would shorten both times; it isn't included here.

<details>
<summary>All speedups, including a Raspberry Pi 5, and how they were measured</summary>

| Format | Windows CLI | Windows Python API | Pi 5 CLI | Pi 5 Python API |
|---|---:|---:|---:|---:|
| ZIP | 74× | 21× | 295× | 42× |
| PDF | 111× | 94× | 579× | 127× |
| RSS | 93× | 29× | 479× | 81× |
| DOCX | 108× | 88× | 886× | 147× |
| PPTX | 105× | 39× | 766× | 72× |
| HTML | 104× | 33× | 830× | 68× |
| XLSX | 106× | 46× | 881× | 91× |
| XLS | 111× | 87× | 1,288× | 293× |
| EPUB | 107× | 30× | 997× | 104× |
| JSON | 110× | 56× | 1,419× | 479× |
| Text | 107× | 67× | 1,344× | 450× |
| CSV | 111× | 59× | 1,356× | 422× |

- **Machines:** Windows 11 Pro on an AMD Ryzen 7 7800X3D with 32 GB, and a
  Raspberry Pi 5 with 16 GB running 64-bit Raspberry Pi OS. Both tools ran on the
  same machine with the same files.
- **Inputs:** 64 synthetic test files and 19 public documents from the
  [benchmark corpus](benchmarks/corpus_manifest.json), including two arXiv papers.
- **Modes:** *CLI* starts a new process for every file (3 runs per file).
  *Python API* creates one converter and calls it repeatedly (5 calls per file).
- **Statistic:** each file's median time. For each format, the charts and table
  use the geometric mean of those medians, and the speedup is the ratio of the two.
- **Versions:** pinned [MarkItDown 0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10) with all extras (Python 3.12 on Windows,
  3.13 on the Pi) against a markitfast 0.0.1 development build from 2026-12-12.
- **Not yet equal:** output quality is still being matched to MarkItDown, and the
  benchmark disables MarkItDown's audio transcription and YouTube transcripts.

- **Earlier runs:** on an Apple M5, repeated Python calls converted a generated
  100,000-row CSV in 4.5 ms, about 40× faster than MarkItDown
  ([speed audit](docs/SPEED_AUDIT.md#fresh-same-machine-measurements)).

The numbers are in [2026-12-12.json](benchmarks/results/2026-12-12.json).
To measure your own machine, follow the [benchmark guide](benchmarks/README.md).

</details>

## Quick start

Install stable Rust with [rustup](https://rustup.rs/) (minimum Rust 1.89).
From the repository root, convert the included [CSV sample](tests/fixtures/people.csv).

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

From Python, [build the package](docs/USAGE.md#python) and change one import:

```python
from markitfast import MarkItDown  # was: from markitdown import MarkItDown

result = MarkItDown().convert("tests/fixtures/people.csv")
print(result.markdown)
```

[CLI options](docs/USAGE.md#command-line) · [Python setup](docs/USAGE.md#python) · [Rust examples](docs/USAGE.md#rust)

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
| ZIP | Supported files converted recursively under file headings, subject to [archive limits](docs/USAGE.md#input-limits). |
| PDF (`.pdf`) | Pure-Rust local text, multi-column reading order, and bordered/borderless table extraction (`pdf` feature, enabled by default), with opt-in OCR hook (`ocr` feature). |
| Images (`.jpg`, `.png`, `.gif`, `.webp`, `.bmp`, `.tiff`) | Native pure-Rust EXIF/XMP/dimension metadata, with optional LLM captions (`llm` feature). |
| Audio (`.wav`, `.mp3`, `.m4a`, `.mp4`, `.flac`, `.ogg`, `.aac`) | Native pure-Rust RIFF/tag metadata, with optional transcription hooks (`audio` feature). |
| Web and cloud services | Offline Bing SERP and YouTube HTML extraction, plus opt-in Azure Document Intelligence and Content Understanding clients (`llm` feature). |

## Roadmap

The next work covers full MarkItDown Python and CLI parity, upstream pytest compatibility, hardening, and benchmarks. Check the [roadmap](docs/PLAN.md) for goals and the [delivery board](docs/BOARD.md) for verification details.

## Project guides

- [Using markitfast](docs/USAGE.md) covers installation, examples, limits, and troubleshooting.
- [Contributing](CONTRIBUTING.md) covers development setup, tests, and pull requests.
- [Compatibility specification](docs/COMPATIBILITY_SPEC.md) describes the upstream behavior the port targets.
- [Benchmark guide](benchmarks/README.md) explains how to compare speed and output quality.

## License

[MIT](LICENSE). markitfast is a Rust reimplementation of
[Microsoft MarkItDown](https://github.com/microsoft/markitdown), which is also
MIT-licensed. Parts of the Python package are adapted from MarkItDown v0.1.10,
and its test suite is included unchanged for compatibility checks. Both keep
Microsoft's copyright notice; see
[third-party notices](THIRD_PARTY_NOTICES.md). markitfast is an independent
project, not affiliated with or endorsed by Microsoft.
