# Using markitfast

The source examples use stable Rust 1.89 or later and
[files included in the repository](../tests/fixtures/NOTICE.md). See the
[supported formats](../README.md#supported-formats) before choosing a file.

## Prebuilt binaries and wheels

Starting with v0.1.0, these packages run without Rust.

### Python wheels

`python -m pip install markitfast` installs a prebuilt abi3 wheel for CPython
3.10 or later on Linux (glibc and musl, x86_64 and arm64), macOS (universal2)
and Windows x64. Other platforms build from the sdist, which needs Rust.
The package runs from the command line as `python -m markitfast`. It does not
install a `markitfast` command.

### CLI archives

Each [release](https://github.com/AwaleSagar/markitfast/releases) has an
archive per platform: Linux x86_64 and arm64 (static musl builds), macOS arm64
and x86_64, and Windows x64. Each archive holds the `markitfast` executable
(`markitfast.exe` on Windows) and its licence files.

With the [GitHub CLI](https://cli.github.com/), download the latest archive
and `SHA256SUMS`, then check the checksum and build provenance. Replace the
pattern with your platform.

```sh
gh release download --repo AwaleSagar/markitfast \
  --pattern '*x86_64-unknown-linux-musl*' --pattern SHA256SUMS
sha256sum -c SHA256SUMS --ignore-missing    # macOS: shasum -a 256 -c SHA256SUMS --ignore-missing
gh attestation verify markitfast-*.tar.gz --repo AwaleSagar/markitfast
```

On Windows, print the hash in PowerShell and compare it with the matching line
in `SHA256SUMS`, then unpack the archive and add its folder to your `PATH`
(search Windows for "Edit environment variables for your account").

```powershell
(Get-FileHash markitfast-*-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash
Expand-Archive markitfast-*-x86_64-pc-windows-msvc.zip -DestinationPath .
```

The macOS binaries are not notarized. If you downloaded one with a browser and
macOS says it cannot verify the developer, remove the quarantine flag with
`xattr -d com.apple.quarantine markitfast`. Downloads made with `gh` or
`curl` are not flagged.

The CLI archives include both local OCR backends but not the opt-in
[HTTP, plugin and Azure features](#optional-http-and-plugin-support). Build from
source with Cargo features for those.

## Build from source

Install [stable Rust](https://rustup.rs/) 1.89 or later and clone the repository.

```sh
git clone https://github.com/AwaleSagar/markitfast.git
cd markitfast
```

**CLI.** Run one conversion through Cargo, or install the CLI for repeated use.
Cargo normally puts the executable in `~/.cargo/bin`, which must be on your `PATH`.

```sh
cargo run --locked -- tests/fixtures/people.csv
cargo install --locked --path crates/markitfast-cli
```

**Python.** Build a release version of the package into a virtual environment
at the repository root. On Windows PowerShell, activate it with
`.venv\Scripts\Activate.ps1`. Rebuild after Rust changes.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install "maturin>=1.7,<2"
maturin develop --locked --release --manifest-path crates/markitfast-py/Cargo.toml
```

## Command line

These examples use files from the repository. From a source checkout without
an installed CLI, replace `markitfast` with `cargo run --locked --`.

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
| `--warn-scanned-pages`, `--fail-on-scanned-pages` | Report PDF pages that have no text layer on standard error; the second also exits `1` without writing output. See [scanned PDFs](#scanned-pdfs-and-ocr). |
| `--ocr[=BACKEND]`, `--ocr-language` | Run OCR on scanned PDF pages with `tesseract` (the default), `builtin` or `llm`. Release builds include the first two; from source, use the `ocr-builtin` Cargo feature. See [scanned PDFs](#scanned-pdfs-and-ocr). |
| `--email-details` | Add Cc, Bcc, the date (UTC) and attachment names to Outlook `.msg` output. Hidden attachments, such as signature logos, are marked `(hidden)`. Exchange senders show their SMTP address, when the file has one, instead of an internal `/O=...` name. `markitdown` has no such option. In Rust, use `ConversionOptions::with_email_details(true)`. |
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

Install the package from PyPI in a virtual environment with Python 3.10 or
later. On Windows PowerShell, activate it with `.venv\Scripts\Activate.ps1`.
To work from a checkout instead, see [build from source](#build-from-source).

```sh
python -m venv .venv
. .venv/bin/activate
python -m pip install markitfast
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

## Scanned PDFs and OCR

A scanned PDF page holds a picture of text and no text layer. By default such
pages produce no Markdown, as in MarkItDown, so a scan can convert to an empty
string. Two opt-in settings change that. Neither alters default output.

**Warnings.** Ask for a report of pages without a text layer. The Markdown
stays the same; the warning goes to a side channel.

| Interface | Setting | Where the warning goes |
|---|---|---|
| CLI | `--warn-scanned-pages` | Standard error: `markitfast: warning: page 1: no text layer ...` |
| CLI | `--fail-on-scanned-pages` | The same, then exit `1` without writing output |
| Python | `MarkItDown(warn_on_scanned_pages=True)` or the same keyword per call | `result.warnings` and `warnings.warn(..., ScannedPageWarning)` |
| MCP | `markitfast-mcp --warn-scanned-pages` | An extra `Warning: ...` text block after the Markdown |
| Rust | `ConversionOptions::with_warn_on_scanned_pages(true)` | `DocumentConverterResult::warnings` (`WarningKind::ScannedPage`, page number, message) |

In Python, passing `warn_on_scanned_pages=True` or `ocr=...` to `MarkItDown(...)`
selects the Rust PDF backend even when the optional Python PDF libraries are
installed. Passing them per call instead raises `ValueError` while the Python PDF
backend is active; construct with `pdf_backend="rust"` to use them per call.

In Python, make the warning an error with
`warnings.simplefilter("error", markitfast.ScannedPageWarning)`. Warnings from
PDFs inside a ZIP name the member. A page counts as scanned when it draws an
image and has no text, or fewer than 15 characters with an image over a
quarter of the page.

**OCR.** OCR recovers the text of scanned pages. It never runs unless you ask.
Choose a backend by name:

| Backend | Needs | Reads |
|---|---|---|
| `builtin` | A release from 0.2.0, or a build with the `ocr-builtin` feature. No program, download or network access | Printed text in Latin-script languages, with headings, lists, columns and tables |
| `tesseract` (what plain `--ocr` uses) | The Tesseract program and its language data | Any language Tesseract has data for; plain text |
| `llm` | A vision model and its API key | Whatever the model reads |

On our [53 simulated scans](ocr/BENCHMARKS.md), the baseline, Tesseract, got 11.0% of
words wrong. The built-in engine got 3.2% wrong and read a 53-page PDF 2.3–4.1×
faster. On 16 real scans both did much worse: 25.3% of words wrong for the built-in
engine and 33.4% for Tesseract. Try both on your own files.

**Built-in engine.** The wheels and CLI archives include it from 0.2.0. When you
build the CLI from source, add `--features ocr-builtin`; it adds about 5 MB.

```sh
markitfast --ocr=builtin tests/fixtures/pdf/sample_scanned_image.pdf
# SCANNED PAGE NO TEXT LAYER
```

```python
from markitfast import MarkItDown

result = MarkItDown(ocr="builtin").convert("scan.pdf")
```

```rust
use std::sync::Arc;
use markitfast_core::converters::pdf::BuiltinOcr;
use markitfast_core::{ConversionOptions, MarkItFast};

let ocr = Arc::new(BuiltinOcr::new());
let converter = MarkItFast::with_pdf_ocr_backend(ConversionOptions::default(), ocr);
```

- **Languages.** It reads Latin-script languages without being told which. A
  language in another script, such as `ja` or `rus`, is an error that points to
  Tesseract.
- **Pages.** It straightens tilted pages and turns pages scanned sideways or
  upside down. Tables become Markdown tables, or HTML when cells are merged.
- **Images.** JPEG (gray, color and CMYK), Group 3 one-dimensional and Group 4
  fax, and raw or Flate-compressed gray and RGB. JPEG 2000, JBIG2 and
  two-dimensional Group 3 images are skipped; with warnings on, the warning
  names the encoding. Tesseract reads JPEG 2000 and two-dimensional Group 3.
- **Limits.** Not for handwriting, formulas or standalone image files. Small or
  damaged receipts are its weakest case. The image limits below apply, and a
  conversion timeout stops it between steps of a page.

**Tesseract.** Install
[Tesseract](https://tesseract-ocr.github.io/tessdoc/Installation.html) 4 or
later (`brew install tesseract`, `apt install tesseract-ocr`) and add language
data for languages other than English.

```sh
cargo run --locked --features ocr -- --ocr tests/fixtures/pdf/sample_scanned_image.pdf
# SCANNED PAGE NO TEXT LAYER
cargo run --locked --features ocr -- --ocr --ocr-language deu+eng scan.pdf
```

```python
from markitfast import MarkItDown

result = MarkItDown(ocr="tesseract", ocr_language="en").convert("scan.pdf")
```

```rust
use std::sync::Arc;
use markitfast_core::converters::pdf::TesseractOcr;
use markitfast_core::{ConversionOptions, MarkItFast};

let options = ConversionOptions::default().with_language("en");
let converter = MarkItFast::with_pdf_ocr_backend(options, Arc::new(TesseractOcr::new()));
```

For the MCP server, start it with `markitfast-mcp --ocr tesseract` (or `builtin`).
The Python wheel includes the Tesseract code; Rust builds need `--features ocr`. Default builds
never start a subprocess. Only pages classified as scanned are sent to OCR.

- **Language.** `ConversionOptions::language` (`--ocr-language`,
  `ocr_language=`) takes Tesseract codes such as `eng` or `deu+eng`, or BCP-47
  tags such as `en`, `pt-BR` or `zh-Hant`. Other values are rejected before
  Tesseract runs. Without a language, Tesseract reads English.
- **Images.** JPEG, JPEG 2000 and CCITT fax images are passed to Tesseract as
  they are. Raw and Flate-compressed gray or RGB images become PNG files, and
  small 8-bit images are doubled in size first. JBIG2, indexed-color and CMYK
  raw images are skipped; with warnings on, the warning names the encoding.
- **Safety.** Tesseract runs directly, never through a shell, and reads the
  image from standard input. Each image is limited to 32,767 pixels per side,
  128 megapixels and 32 MiB encoded, and its decoded size must fit the
  unpacked-byte limit; these are checked before anything is decoded. OCR reads
  at most 32 images per page, and a document with more than 10,000 OCR images
  stops with a limit error. Recognized text counts toward `PdfLimits`. Tesseract is killed when the conversion timeout or its
  own 120-second limit per image (`TesseractOcr::with_timeout`) passes.
- **Errors.** A missing `tesseract` program is a `MissingDependency` error
  (exit `1` in the CLI). Python's `FileConversionException` lists the
  `MissingDependencyException` from the PDF converter.

**Vision models.** `--ocr=llm` sends page images to the OpenAI-compatible
vision model set by `MARKITFAST_LLM_MODEL`, `MARKITFAST_LLM_API_KEY` and
`MARKITFAST_LLM_BASE_URL`. It needs `--features ocr,llm`. In Rust, wrap any
`ImageCaptioner` in `VisionOcrBackend`. The Python package does not offer
`ocr="llm"` yet. Page images leave your machine with this backend.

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
| `markitfast` is missing from your shell | The pip package has no `markitfast` command; run `python -m markitfast`. For the binary or `cargo install`, check that its folder is on `PATH`. |
| macOS cannot verify the developer of `markitfast` | Run `xattr -d com.apple.quarantine markitfast`. See [CLI archives](#cli-archives). |
| `import markitfast` fails | Activate the virtual environment you installed into. After `maturin develop`, rebuild when Rust code changes. |
| pip tries to compile Rust | Your platform or Python version has no prebuilt wheel. Use Python 3.10+ on a [supported platform](#python-wheels), or install Rust. |
| A URL produces a file error | Save the document locally and pass its path. |
| An archive omits a file | Empty entries, unsupported compression methods, and files that cannot be converted may be skipped. Resource-limit errors stop conversion. |
| Output differs from MarkItDown | Record the input type, options, and a minimal example. Follow the [reporting guide](../CONTRIBUTING.md#report-a-problem). |
