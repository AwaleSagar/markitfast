# Using markitfast

Start in the repository root with stable Rust 1.85 or later. The examples use
[files included in the repository](../tests/fixtures/NOTICE.md). See the
[supported formats](../README.md#supported-formats) before choosing a file.

## Command line

Run one conversion through Cargo, or install the CLI from this checkout for
repeated use.

```sh
cargo run --locked -- tests/fixtures/people.csv
cargo install --locked --path crates/markitfast-cli
```

Cargo normally puts the installed executable in `~/.cargo/bin`. Once that
directory is on your `PATH`, you can run `markitfast` from any directory.

```sh
markitfast tests/fixtures/docx/sample.docx -o sample.md
markitfast tests/fixtures/pptx/sample.pptx
markitfast -x csv < tests/fixtures/people.csv
```

| Argument | Behavior |
|---|---|
| `FILENAME` | Open a local file. Omit it to read standard input. |
| `-x`, `--extension` | Supply a format hint for standard input, such as `csv` or `.csv`. File paths use their own extension. |
| `-o`, `--output` | Write UTF-8 Markdown to the given path, replacing its contents. The default is standard output. |
| `-h`, `--help` | Show the available options. |
| `-V`, `--version` | Print the CLI version. |

A successful conversion exits with code `0`. A conversion or file error exits
with `1` and writes a diagnostic to standard error. Invalid arguments exit with `2`.

## Python

The Python package needs Python 3.10 or later and the Rust toolchain.
These commands use a virtual environment at the repository root. On Windows
PowerShell, activate it with `.venv\Scripts\Activate.ps1`.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install "maturin>=1.7,<2"
maturin develop --locked --release --manifest-path crates/markitfast-py/Cargo.toml
```

Use a local path or a binary stream. The stream example supplies an extension
because an in-memory buffer has no filename.

```python
from io import BytesIO
from pathlib import Path
from markitfast import MarkItDown

converter = MarkItDown()
path = Path("tests/fixtures/people.csv")
result = converter.convert(path)
print(result.markdown)

stream = BytesIO(path.read_bytes())
assert converter.convert_stream(stream, file_extension=".csv").markdown == result.markdown
```

The wrapper exposes `convert`, `convert_local`, and `convert_stream`. Results
have read-only `markdown`, `title`, and `text_content` properties. The title can
be `None`. The bindings release the GIL during Rust conversion.

### Migrating from MarkItDown

Change the import to `from markitfast import MarkItDown` and try a local file
first. Compare the Markdown and title on representative documents before
switching a pipeline. Some keyword arguments are accepted but ignored.
Passing `enable_plugins=True` currently has no effect.

URI and HTTP response conversion, Python plugin registration, and the upstream
exception hierarchy remain open work. The current bindings translate Rust
conversion errors to `ValueError`. See the [target API](COMPATIBILITY_SPEC.md#python-api)
for the complete interface planned for compatibility.

## Rust

In a separate Cargo project, point the dependency at your local checkout.
Replace the example path with the path to `crates/markitfast-core`.

```toml
[dependencies]
markitfast-core = { path = "../markitfast/crates/markitfast-core" }
```

For a local file, call `MarkItFast::new().convert_file(path)`. For a byte
slice or reader, pass a `StreamInfo` with any hints you have. This example
runs without a sample file.

```rust
use markitfast_core::{ConversionOptions, MarkItFast, StreamInfo};
use std::time::Duration;

fn main() -> Result<(), markitfast_core::Error> {
    let options = ConversionOptions {
        max_input_bytes: 8 * 1024 * 1024,
        timeout: Some(Duration::from_secs(5)),
        ..Default::default()
    };
    let converter = MarkItFast::with_options(options);
    let info = StreamInfo::with_extension(".csv");
    let result = converter.convert_bytes(b"name,city\nAda,London\n", &info)?;
    print!("{}", result.markdown);
    Ok(())
}
```

To extract the article from a saved Wikipedia page, pass the HTML bytes with
`StreamInfo` fields `extension: Some(".html".into())` and `url: Some(page_url)`.
The URL identifies the page. The converter reads the HTML you supply.

Generate the local Rust API reference from the repository root with
`cargo doc --locked --no-deps -p markitfast-core --open`.

## Input limits

The Rust core uses the following defaults. Archive budgets apply across a
conversion, including nested archives and ZIP-based Office files.

| Limit | Default |
|---|---:|
| Input size | 512 MiB |
| Uncompressed bytes per archive member | 32 MiB |
| Total uncompressed bytes | 128 MiB |
| Archive entries | 10,000 |
| Archive nesting depth | 16 |
| Expansion ratio after the 1 MiB grace threshold | 100× |
| Timeout | None |

Set `ConversionOptions` and `ArchiveLimits` in Rust to change these values.
Archive limits govern total unpacked bytes and nesting depth by default.
If you also set a custom general limit, the tighter limit applies. The core
checks timeouts during processing.

The CLI buffers standard input and the Python wrapper reads the entire stream
before passing it to Rust. For large inputs, prefer a local file or Rust's
`convert_reader`, which enforces the input size limit while reading.

## Troubleshooting

| Symptom | What to check |
|---|---|
| `markitfast` is missing from your shell | Run through Cargo or check the Cargo install directory on `PATH`. |
| `import markitfast` fails | Activate the environment where you ran `maturin develop`. Rebuild after Rust changes. |
| A URL produces a file error | Save the document locally and pass its path. |
| An archive omits a file | Empty entries, unsupported compression methods, and files that cannot be converted may be skipped. Resource-limit errors stop conversion. |
| Output differs from MarkItDown | Record the input type, options, and a minimal example. Follow the [reporting guide](../CONTRIBUTING.md#report-a-problem). |
