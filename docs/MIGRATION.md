# Moving from MarkItDown v0.1.10

Use a separate environment while comparing the two packages. From the
repository root, follow the [Python source build](USAGE.md#build-from-source) or build and
install the local project with `python -m pip install ./crates/markitfast-py`.
The distribution and import are named `markitfast`. Existing installations
of `markitdown` stay separate.

## Start with a local file

Change `from markitdown import MarkItDown` to the import below. You can keep
the class name, conversion call and result accessors.

```python
from markitfast import MarkItDown

converter = MarkItDown()
result = converter.convert("tests/fixtures/people.csv")
print(result.markdown)
```

Reuse the converter across documents. Use binary streams with a
`StreamInfo(extension=".csv")` hint when the file name is unavailable.
Catch `ResourceLimitExceeded` separately from `FileConversionException`.
Review the [input limits](USAGE.md#input-limits) before increasing budgets.

## Choose the right entry point

| Need | Command or option |
|---|---|
| Local CLI without Python | `cargo run --locked -- tests/fixtures/people.csv` |
| HTTP and HTTPS in the Rust CLI | `cargo run --locked --features http -- https://example.org/` |
| Python CLI with your installed plugins | `python -m markitfast --list-plugins`, then `python -m markitfast -p file.rtf` |
| Native PDF extraction independent of installed packages | `MarkItDown(pdf_backend="rust")` |
| Python PDF extraction for closer reference behavior | Install the `pdf` extra and use `MarkItDown(pdf_backend="python")` |
| Python plugin registration | `MarkItDown(enable_plugins=True)` loads the `markitdown.plugin` entry point group. |

By default, Python uses the Python PDF implementation when both
`pdfplumber` and `pdfminer` are installed. Otherwise it uses Rust. Pin the
backend if output stability or latency matters. Rust can recover tables and
reading order that differ from the reference. Compare actual table cells
and column order on your own PDFs. Scans need OCR, which runs in the Rust
backend; see [scanned PDFs and OCR](USAGE.md#scanned-pdfs-and-ocr) and the
[OCR benchmarks](ocr/BENCHMARKS.md).

The optional `office`, `outlook`, `web` and `pdf` extras supply Python
dependencies for the corresponding adapters. To install extras from source,
run, for example, `python -m pip install './crates/markitfast-py[pdf,office]'`.
Use trusted plugins only. Some import `markitdown` themselves and require it
in the same environment.

Installing the `audio-transcription` extra enables the Python audio converter
to send supported recordings to Google's speech service. Only use this
environment with recordings you may share. Compressed formats can require
FFmpeg, and the recognizer may need FLAC on your platform. Image and audio
metadata can differ with ExifTool availability.

## Connect an MCP client

Install the optional server from the repository root.

```sh
python -m pip install './crates/markitfast-py[mcp]'
markitfast-mcp
```

For a client that launches a subprocess, set the command to the absolute
path of the environment's `markitfast-mcp` executable. Leave arguments empty
for stdio. The tool is `convert_to_markdown` and takes a `uri` string, such
as `data:text/plain,Hello%20world`. Use an absolute `file:` URI for local
files. Set `MARKITDOWN_ENABLE_PLUGINS=true` only for trusted plugins.

For local HTTP, run `markitfast-mcp --http` and point the client at
`http://127.0.0.1:3001/mcp`. The legacy SSE endpoint is `/sse`. The server
has no authentication. Clients can read files and fetch URLs using the
server's privileges. Prefer stdio and keep HTTP isolated from untrusted
clients. Run the [transport tests](../tests/mcp/test_server.py) with
`python -I -m pytest tests/mcp` in the activated environment with pytest installed.

## Before switching production traffic

Run both packages on the same representative inputs and compare titles,
Markdown bytes, exceptions and end-to-end timings. The Rust CLI adds a
newline to stdout. Use `-o` to compare raw Markdown. Archive headings include
the source path, so pass the same path to both converters. Review the
[known gaps](COMPLETION_PLAN.md) and [measurements](../benchmarks/REPORT.md)
before relying on compatibility. To roll back, restore the original import
or CLI command in the existing MarkItDown environment.
