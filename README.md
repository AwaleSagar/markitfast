# markitfast

Convert local documents to Markdown for language models and search pipelines.
Use the command line, Python, or Rust. The default CLI needs no Python installation.

**In development.** Build from source for now. The project targets compatibility
with [Microsoft MarkItDown v0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10).
PDF conversion and full Python and CLI compatibility are still in progress.

## Quick start

Install stable Rust with [rustup](https://rustup.rs/) (minimum Rust 1.85).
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

## Roadmap

The next work covers PDF, images, audio, web services, and the remaining
MarkItDown APIs. Check the [roadmap](docs/PLAN.md) for goals and the
[delivery board](docs/BOARD.md) for verification details.

## Project guides

- [Using markitfast](docs/USAGE.md) covers installation, examples, limits, and troubleshooting.
- [Contributing](CONTRIBUTING.md) covers development setup, tests, and pull requests.
- [Compatibility specification](docs/COMPATIBILITY_SPEC.md) describes the upstream behavior the port targets.
- [Benchmark guide](benchmarks/README.md) explains how to compare speed and output quality.

## License

[MIT](LICENSE). markitfast is an independent project with no affiliation with or
endorsement from Microsoft.
