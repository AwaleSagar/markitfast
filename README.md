# markitfast

**A fast Rust drop-in replacement for [MarkItDown](https://github.com/microsoft/markitdown).** It converts PDF, Office files, HTML and more into Markdown for LLM and RAG pipelines.

> ⚠️ **Early development.** Plain text, CSV, JSON, XML, RSS/Atom, HTML, Wikipedia, DOCX, PPTX, XLSX/XLS, EPUB, Jupyter notebooks, recursive ZIP, and Outlook MSG convert in pure Rust. PDF, images, audio, and full Python parity are in progress. See the [roadmap](#roadmap).
>
> markitfast is an independent project. It is not affiliated with or endorsed by Microsoft.

## Why

- **Same interface.** Change one import and keep your code:
  ```python
  # from markitdown import MarkItDown
  from markitfast import MarkItDown

  result = MarkItDown().convert("report.pdf")
  print(result.markdown)
  ```
- **Fast.** Native Rust, with no Python parsing libraries. The Python wrapper releases the GIL, so threads convert files in parallel.
- **Local.** Strong PDF conversion, including tables, with no cloud service.
- **Every format MarkItDown supports**, including HTML, images, audio, ZIP, EPUB, Jupyter notebooks and Outlook MSG.

## Install (not yet published)

```sh
cargo install markitfast       # command line
pip install markitfast         # Python
```

## Command line

Same flags as `markitdown`:

```sh
markitfast data.csv                 # Markdown to stdout
markitfast data.csv -o data.md      # to a file
cat data.csv | markitfast -x csv    # from stdin, with a format hint
```

## Rust

```rust
use markitfast_core::MarkItFast;

let result = MarkItFast::new().convert_file("data.csv")?;
println!("{}", result.markdown);
```

## Roadmap

Full plan: [docs/PLAN.md](docs/PLAN.md).

| Format | Status |
|---|---|
| Plain text, CSV | ✅ done |
| JSON, XML, RSS/Atom | ✅ done |
| HTML (and Wikipedia) | ✅ done |
| DOCX, PPTX | ✅ done |
| XLSX, XLS | ✅ done |
| EPUB, Jupyter notebooks, ZIP | ✅ done |
| Outlook MSG | ✅ done |
| PDF (with tables) | 🚧 in progress |
| Images (EXIF, AI-written captions) | ✅ done |
| Audio (metadata, transcription hook) | ✅ done |
| Python drop-in package | 🚧 started |

## Repository layout

```
crates/
  markitfast-core/   the converters (Rust library)
  markitfast-cli/    the `markitfast` command
  markitfast-py/     Python bindings (PyO3 + maturin)
docs/PLAN.md         porting plan
tests/fixtures/      sample documents
```

## Contributing

Contributions are welcome, including AI-assisted ones.

- [CONTRIBUTING.md](CONTRIBUTING.md): setup, workflow, commit format, AI-use policy
- [CODE_STYLE.md](CODE_STYLE.md): Rust conventions and the lints CI enforces
- [AGENTS.md](AGENTS.md): instructions for AI coding agents (Codex, Claude Code,
  Copilot, Cursor, Gemini CLI and others)

Quick start (Rust 2024 edition, minimum Rust 1.85):

```sh
cargo test
cargo run -- tests/fixtures/people.csv

# Python package
pip install maturin
cd crates/markitfast-py && maturin develop
```

## License

MIT. See [LICENSE](LICENSE).
