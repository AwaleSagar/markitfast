# Using markitfast

Start in the repository root with stable Rust 1.89 or later. The examples use
[files included in the repository](../tests/fixtures/NOTICE.md). See the
[supported formats](../README.md#supported-formats) before choosing a file.

## Prebuilt binaries and wheels

v0.0.1 is source-only. From the next release, you will not need Rust:

- **CLI.** Each [GitHub release](https://github.com/AwaleSagar/markitfast/releases)
  includes an archive per platform: Linux x86_64 and arm64 (static musl builds),
  macOS arm64 and x86_64, and Windows x64. Check the download against the
  release's `SHA256SUMS` (for example `sha256sum -c SHA256SUMS --ignore-missing`),
  unpack it and put `markitfast` (`markitfast.exe` on Windows) on your `PATH`.
  To verify where an archive was built, run
  `gh attestation verify <archive> --repo AwaleSagar/markitfast`.
- **Python.** Once the package is on [PyPI](https://pypi.org/project/markitfast/),
  `python -m pip install markitfast` installs a prebuilt wheel for CPython 3.10
  or later on Linux (glibc and musl, x86_64 and arm64), macOS (universal2) and
  Windows x64. Other platforms build from the sdist, which needs Rust.

The CLI archives use the default, pure Rust build, without the opt-in
[HTTP, plugin and Azure features](#optional-http-and-plugin-support). Build from
source with Cargo features for those.

## Command line

With a [prebuilt binary](#prebuilt-binaries-and-wheels), replace
`cargo run --locked --` with `markitfast`. From source, run one conversion
through Cargo, or install the CLI from this checkout for repeated use.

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
| `FILENAME` | Open a local path, or a `file:` or `data:` URI. Omit it to read standard input, which is bounded by `max_input_bytes`. |
| `-x`, `--extension` | Extension hint (trimmed, lower-cased, leading `.` added). Applies to standard input and files. |
| `-m`, `--mime-type` | MIME hint with exactly one `/`, else `Invalid MIME type: ...` on standard output and exit `1`. |
| `-c`, `--charset` | Charset hint, else `Invalid charset: ...` on standard output and exit `1`. |
| `-o`, `--output` | Write UTF-8 Markdown to the path with no added newline. The default is standard output, which gets one trailing newline as Python's `print` does. |
| `-d`, `--use-docintel`, `-e`, `--endpoint`, `--docintel-model-id`, `--docintel-features`, `--docintel-query-fields` | Azure Document Intelligence. The endpoint defaults to `MARKITDOWN_DOCINTEL_ENDPOINT`. Requires a filename. REST calls need the `llm` Cargo feature. |
| `--use-cu`, `--use-content-understanding`, `--cu-endpoint`, `--cu-analyzer`, `--cu-file-types` | Azure Content Understanding, mutually exclusive with `-d`. The endpoint defaults to `MARKITDOWN_CU_ENDPOINT`. REST calls need the `llm` Cargo feature. |
| `-p`, `--use-plugins`, `--list-plugins` | The default binary has no Python plugins. For entry points, use the Python CLI or the opt-in bridge below. |
| `--keep-data-uris` | Keep full `data:` URIs in the output. |
| `-h`, `--help` | Show the `markitdown` help text. |
| `-v`, `--version` | Print `markitfast <version>`. |

A successful conversion exits with code `0`. A conversion or file error exits
with `1` and writes a diagnostic to standard error. Invalid arguments print the usage and an `argparse`-style message to standard error and exit with `2`. Invalid hints and missing service settings print their message to standard output and exit `1`, as `markitdown` does.

### Optional HTTP and plugin support

The default binary runs offline. Build with `--features http` to fetch
HTTP and HTTPS sources. Requests have a 60-second timeout, a five-redirect
limit and the same input cap as local conversions.

The Rust Azure clients (`--features llm`) require HTTPS endpoints. Document
Intelligence and Content Understanding only poll URLs with the same host and
effective port as the configured endpoint. Neither client follows redirects.
By default, submitting the document and polling for results share a 120-second
timeout. In Rust, `ConversionOptions::timeout` overrides the service timeout.

For plugins, use `python -m markitfast -p` in an environment with the package
and plugin installed. To run those commands from the Rust binary, enable
`python-plugins` and point `MARKITFAST_PLUGIN_PYTHON` at the absolute path
of the environment's interpreter. Only `-p` and `--list-plugins` invoke it.
The selected interpreter runs the whole command in isolated mode.

```sh
export MARKITFAST_PLUGIN_PYTHON="$PWD/.venv/bin/python"
cargo run --locked --features python-plugins -- --list-plugins
```

## Python

The Python package needs Python 3.10 or later. A
[prebuilt wheel](#prebuilt-binaries-and-wheels) needs nothing else; building
from source also needs the Rust toolchain.
These commands build from source in a virtual environment at the repository root. On Windows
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

Results expose `markdown`, an optional `title`, and `text_content` as a
writable alias for `markdown`. The bindings release the GIL during Rust conversion.
Use `convert_uri` for HTTP, HTTPS, file and data URIs, or `convert_response`
for an existing HTTP response. Only fetch URLs you intend to contact.

With `requests` installed, the built-in session allows 10 seconds to connect
and 60 seconds between reads. The `urllib` fallback uses a 60-second socket
timeout. These limits apply to individual operations, so a download can take
longer. If you pass `MarkItDown(requests_session=...)`, that session controls
its own timeouts.

### Migrating from MarkItDown

Change the import to `from markitfast import MarkItDown` and try a local file
first. Compare the Markdown and title on representative documents before
switching a pipeline. Use `register_converter` for custom converters.
`MarkItDown(enable_plugins=True)` loads installed `markitdown.plugin` entry
points. Enable only plugins you trust. Catch `ResourceLimitExceeded` for
resource limits and `FileConversionException` for failed conversion attempts.

See the [migration guide](MIGRATION.md) for PDF backend selection, optional
dependencies, MCP setup, and differences between the Python and native CLIs.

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
| CSV cells, including padding | 8,388,608 (fixed) |
| Uncompressed bytes per archive member | 32 MiB |
| Total uncompressed bytes | 128 MiB |
| Archive entries | 10,000 |
| Archive nesting depth | 16 |
| Expansion ratio after the 1 MiB grace threshold | 100× |
| Timeout | None |

Use `ConversionOptions` and `ArchiveLimits` in Rust for the configurable limits.
Archive limits govern total unpacked bytes and nesting depth by default.
If you also set a custom general limit, the tighter limit applies. The core
checks timeouts during processing.

The CLI and Python wrapper buffer input up to the size limit. In Python,
pass `archive_limits=ArchiveLimits(...)` and `pdf_limits=PdfLimits(...)` to
`MarkItDown` or a conversion call. A ZIP and its embedded Office files share
the expansion budget. The input cap does not bound total process memory.

## Troubleshooting

| Symptom | What to check |
|---|---|
| `markitfast` is missing from your shell | Run through Cargo, or check that the Cargo install directory or the unpacked release archive is on `PATH`. |
| `import markitfast` fails | Activate the environment where you ran `maturin develop`. Rebuild after Rust changes. |
| A URL produces a file error | Save the document locally and pass its path. |
| An archive omits a file | Empty entries, unsupported compression methods, and files that cannot be converted may be skipped. Resource-limit errors stop conversion. |
| Output differs from MarkItDown | Record the input type, options, and a minimal example. Follow the [reporting guide](../CONTRIBUTING.md#report-a-problem). |
