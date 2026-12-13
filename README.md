# markitfast

Convert local documents to Markdown for language models and search pipelines.
Use the command line, Python, or Rust. The default CLI needs no Python installation.

> **100,000 CSV rows to Markdown in 4.5 ms.** Our experimental Rust build was
> **5.3× faster** than the previous build and **about 40× faster** than
> [Microsoft MarkItDown v0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10)
> on this generated CSV. [Early benchmarks](docs/SPEED_AUDIT.md#fresh-same-machine-measurements)
> compare median times for repeated Python calls on an Apple M5.

**In active development.** All core converters are integrated, including pure-Rust
PDF layout and table extraction. We're working on full Python and CLI compatibility.
The latest [benchmark report](benchmarks/REPORT.md) covers 43 CLI and 48 Python
conversions. Six format and interface combinations still miss the quality target.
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
endorsement from Microsoft.
