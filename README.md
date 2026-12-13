<p align="center">
  <img src="docs/images/logo.svg" width="88" alt="">
</p>

<h1 align="center">markitfast</h1>

<p align="center">
  <strong>Convert documents to Markdown for language models and search.</strong><br>
  Use the standalone Rust CLI, the Python package, or the Rust library.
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

> **100,000 CSV rows in 4.5 ms.** An early Rust build ran about **40× faster**
> than [Microsoft MarkItDown v0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10)
> on this [generated CSV](docs/SPEED_AUDIT.md#fresh-same-machine-measurements)
> in repeated Python calls on an Apple M5.

**In active development.** The default CLI runs without Python. All core
converters are integrated, including pure-Rust PDF layout and table extraction.
[Full compatibility](docs/COMPLETION_PLAN.md) is still in progress.
See the [migration guide](docs/MIGRATION.md) for Python, plugins and MCP.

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

After [installing the Python package](docs/USAGE.md#python), try the same CSV.

```python
from markitfast import MarkItDown

result = MarkItDown().convert("tests/fixtures/people.csv")
print(result.markdown)
```

[CLI options](docs/USAGE.md#command-line) · [Python setup](docs/USAGE.md#python) · [Rust examples](docs/USAGE.md#rust)

## Benchmarks

Each cell shows how much faster markitfast ran than MarkItDown v0.1.10
on the same machine, with **cold CLI / warm Python** speedups in that order.
The CLI starts a process for each file. Python reuses one converter.

| December 13, 2026 | PDF | Word | Excel (XLSX) | PowerPoint |
|---|---:|---:|---:|---:|
| macOS · Apple M5 | 125.8× / 150.8× | 124.5× / 122.7× | 133.4× / 66.2× | 129.6× / 64.2× |
| Windows 11 · Ryzen 7 7800X3D | 114.8× / 98.8× | 112.2× / 101.9× | 108.3× / 55.3× | 110.8× / 43.7× |

We tested 43 CLI inputs and 48 Python inputs per machine. The table shows
geometric means of per-file speedups. We timed three CLI runs and five Python
calls per input, reduced to one and three for files over 500,000 bytes.
The [macOS report](benchmarks/REPORT.md) records six misses against the
95% output quality target, including PDF on both interfaces.

[Per-file timings](benchmarks/results/timings.csv) · [All formats](benchmarks/results/speed_summary.json) · [Reproduce the benchmarks](benchmarks/README.md)

<details>
<summary>December 12 Windows charts and one-million-file projection</summary>

These charts use the [earlier Windows measurements](benchmarks/results/2026-12-12.json).
The first shows cold CLI throughput. The second projects the time for a million
sequential conversions from the same measurements.

![Windows CLI throughput for PDF, Word, Excel and PowerPoint, with 105× to 111× speedups](docs/images/markitfast-vs-markitdown-bars.png)

![Projected time for a million sequential conversions on Windows, from 2.0 to 2.9 hours with markitfast](docs/images/markitfast-vs-markitdown-1m-files.png)

</details>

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
| Web & Cloud Services | Offline Bing SERP and YouTube HTML extraction, plus opt-in Azure Document Intelligence and Content Understanding clients (`llm` feature). |

## Roadmap

The [completion plan](docs/COMPLETION_PLAN.md) lists the remaining compatibility
gaps, reliability checks, and benchmarks in order. See the [roadmap](docs/PLAN.md)
for release criteria and the [delivery board](docs/BOARD.md) for verification results.

## Project guides

- [Using markitfast](docs/USAGE.md) covers installation, examples, limits, and troubleshooting.
- [Contributing](CONTRIBUTING.md) covers development setup, tests, and pull requests.
- [Compatibility specification](docs/COMPATIBILITY_SPEC.md) describes the upstream behavior the port targets.
- [Benchmark guide](benchmarks/README.md) explains how to compare speed and output quality.

## License

[MIT](LICENSE). markitfast is an independent project with no affiliation with or
endorsement from Microsoft. See the [third-party notices](THIRD_PARTY_NOTICES.md).
