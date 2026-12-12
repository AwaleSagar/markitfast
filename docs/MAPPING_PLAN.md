# MarkItDown v0.1.10 port mapping

## Coordinator handoff

Resume the existing worktrees. Use [BOARD.md](BOARD.md) for ownership and status,
[COMPATIBILITY_SPEC.md](COMPATIBILITY_SPEC.md) for detailed contracts and the
[pinned source](https://github.com/microsoft/markitdown/tree/v0.1.10/packages/markitdown)
to resolve differences. Match what callers observe. Rust helpers can have different
names and boundaries.

1. Check `git worktree list` and each worker's `git status --short` before assigning
   work. Reuse local edits. Send each worker its board IDs and the relevant rows below.
2. Have the integrator reconcile `converters/mod.rs` and `lib.rs` once per batch.
   Several drafts edit both. Preserve existing registrations and custom overrides.
3. Start with P3-1/2 and the shared dispatch tests. Verify the P3-5/6 drafts
   against the real HTML converter after integration. Recheck Office, media and
   PDF independently. Then run P4 against the combined build.
4. Record results on the board with the commit, upstream symbol, target, test ID,
   observed difference and remaining work. Keep unverified drafts open.

**Snapshot at `62b71ba`.** Only CSV and plain text are registered on main.
The five `swarm-conv-*` worktrees contain drafts. The web and media builds,
PPTX output, ODS fixture and PDF registration need rechecking. The container
suite passed in isolation. ODS is an extension beyond the pinned registry.
These observations are a starting point, not live status.

## Locate the reference from any linked worktree

Run in a markitfast checkout. The first worktree is the main checkout. Both
this handoff and the ignored clone may exist only there. Read them in place.

```sh
root="$(git worktree list --porcelain | sed -n '1s/^worktree //p')"
ref="$root/tmp/markitdown"
pin=06dd724d5ea980f03a25de87a02f5d25c68addd3
test "$(git -C "$ref" rev-parse HEAD)" = "$pin" &&
  test "$(git -C "$ref" rev-parse 'v0.1.10^{commit}')" = "$pin" &&
  git -C "$ref" status --short --branch
src="$ref/packages/markitdown/src/markitdown"
suite="$ref/packages/markitdown/tests"
```

On a fresh checkout with no reference, create it once with
`git clone --depth 1 --branch v0.1.10 https://github.com/microsoft/markitdown.git "$ref"`.
Verify the pin before use. Keep the clone read-only during comparisons. Preserve
upstream license notices for any derived code. The benchmark environment in
[REFERENCE.md](../benchmarks/REFERENCE.md) remains separate.

## P4-2 · Python entry points

Source names below refer to `$src/_markitdown.py`. Implement Python-facing behavior
in `crates/markitfast-py/python/markitfast/`, native bindings in its crate's
`src/lib.rs` and shared conversion logic in `crates/markitfast-core/src/`.
Check signatures, keyword-only arguments, defaults and deprecated arguments
against the source. On main only three of the ten public methods exist.

| MarkItDown method | Target or gap | First comparison |
|---|---|---|
| `__init__` | Replace ignored options with per-instance configuration and registry | Built-ins on by default, plugins off, validate limits, isolate instances |
| `enable_builtins` | Map `MarkItFast::empty` and `with_options` to a persistent registry | Disabled then enabled, repeated call warning, endpoint-dependent converters |
| `enable_plugins` | Replace the boolean attribute with the method and private state. Implement `_load_plugins` | Discover `markitdown.plugin`, load once, warn on failure, test sample plugin |
| `register_converter` | Bridge Python callbacks to `register_first_with_priority` | Lower priority number first, newest first on ties, plugin override survives repeated conversions |
| `register_page_converter` | Delegate to `register_converter` | Check `DeprecationWarning` and registration |
| `convert` | Extend path/stream dispatch to URIs and HTTP responses | Mixed-case schemes, Path vs string, invalid source TypeError, propagate hints |
| `convert_local` | Extend `convert_file` binding to honor metadata | Path defaults, then `stream_info`, then legacy extension/URL overrides |
| `convert_stream` | Replace unbounded `stream.read()` with bounded reads and `convert_reader` or `convert_bytes` | Binary streams, nonzero cursor restoration, nonseekable chunks, early PDF limits |
| `convert_uri` | Port `_uri_utils.py` at the Python boundary | Local file URIs, reject remote/device paths, chunked data URIs, mocked HTTP(S), `mock_url` |
| `convert_url` | Forward to `convert_uri` | Same output, errors and keyword forwarding |
| `convert_response` | Map headers and bounded body to `StreamInfo` and stream conversion | RFC 5987 filename precedence, MIME, charset, URL and caller overrides |

### Public types and dispatch

Check all 16 names in `$src/__init__.py` against Python exports. Only
`MarkItDown` and `DocumentConverterResult` are exported on main.

| Upstream contract | Target and tests |
|---|---|
| `__version__`, `PRIORITY_SPECIFIC_FILE_FORMAT`, `PRIORITY_GENERIC_FILE_FORMAT` | Expose package version and priorities 0.0 and 10.0. Check CLI version against the installed package. |
| `_stream_info.py` • `StreamInfo.copy_and_update` | All six fields already exist in `converter.rs`. Add frozen Python type, ordered overlays and explicit keyword clearing with None. |
| `_base_converter.py` • `DocumentConverter`, `DocumentConverterResult` | Bridge `accepts` and `convert` to `Converter`. Test result construction, title, writable markdown and `text_content` alias, and string conversion. The binding is currently frozen. |
| `_archive.py`, `_pdf_limits.py` • `ArchiveLimits`, `PdfLimits` | Map to `limits.rs`, `archive.rs` and `ConversionContext`. Check validation, per-call overrides, independent threads, shared nested and retry budgets. |
| `_exceptions.py` • `MarkItDownException`, `ResourceLimitExceeded`, `ArchiveLimitExceeded` | Replace blanket PyValueError translation with typed errors. Preserve inheritance and stop fallback on resource violations. |
| `MissingDependencyException`, `UnsupportedFormatException`, `FailedConversionAttempt`, `FileConversionException` | Distinguish no match from failed attempts. Preserve converter identity, ordered attempts and exception details. Test optional dependencies. |
| `_get_stream_info_guesses`, `_normalize_charset`, `_read_charset_sample` | Compare `detect.rs` with ordered guesses, conflicting hints, split UTF-8 samples and final empty hint. |
| `_convert`, `_convert_with_context`, `_pdf_limits_for` | Main's `convert_bytes_in_context` uses one detection and keeps the first error. Test multiple guesses, restored stream positions, options, accumulated failures and exact `markdown::normalize_output` results. |

## P3 · Converter assignments

Each row maps `accepts` and `convert` in `$src/converters/` to a current or
proposed file under `crates/markitfast-core/src/converters/`. Test direct calls
and automatic dispatch. Source stems expand to `_<stem>_converter.py`.
Test stems expand to `$suite/test_<stem>.py`. Run `module_vectors` across groups.
The order below follows the effective upstream registry, including two conditional
Azure converters. The final three use generic priority.

| Board / worker | Source stem and class | Rust target | Test stem and key behavior |
|---|---|---|---|
| P3-9 media | cu · `ContentUnderstandingConverter` | Missing, plan alongside `services.rs` | cu · analyzer modality, MIME aliases, `ContentUnderstandingFileType` |
| P3-9 media | doc_intel · `DocumentIntelligenceConverter` | services.rs | docintel_converter, docintel · `DocumentIntelligenceFileType`, query fields, YAML front matter |
| P3-1 web | csv · `CsvConverter` | csv.rs | csv · BOM, charsets, blank rows, ragged cells, backslashes before pipes |
| P3-5 containers | epub · `EpubConverter` | epub.rs | epub · manifest href decoding, spine order, HTML and archive budgets |
| P3-6 containers | outlook_msg · `OutlookMsgConverter` | msg.rs | outlook_msg · Unicode vs ANSI, code pages and HTML fallback |
| P3-7 pdf | pdf · `PdfConverter` | pdf/ plus missing entry point | pdf · connect content, fonts, layout and tables. Check forms, numbering, ZIP rejection and limits |
| P3-5 containers | ipynb · `IpynbConverter` | ipynb.rs | module_misc · BOM, title and notebook precedence over JSON |
| P3-8 media | image · `ImageConverter` | image.rs | image · metadata, caption hook and missing dependencies |
| P3-8 media | audio · `AudioConverter` | audio.rs | module_misc · metadata, optional transcription and failure behavior |
| P3-3 office | pptx · `PptxConverter` | pptx.rs | pptx · nonempty slide output, groups, charts, notes, SVG, data URIs |
| P3-4 office | xlsx · `XlsConverter` | xlsx.rs | xlsx · legacy workbook routing, sheet order |
| P3-4 office | xlsx · `XlsxConverter` | xlsx.rs | xlsx · sheet views, image relationships, tables and budgets |
| P3-3 office | docx · `DocxConverter` | docx.rs | docx · style maps, OMML math, images, comments and ZIP casing |
| P3-9 media | bing_serp · `BingSerpConverter` | services.rs | module_vectors plus local HTML cases · URL matching, result links and generic fallback |
| P3-9 media | youtube · `YouTubeConverter` | services.rs | youtube · video ID variants, transcript mocks, HTML fallback |
| P3-2 web | wikipedia · `WikipediaConverter` | wikipedia.rs | html · host filtering, article title and body |
| P3-1 web | rss · `RssConverter` | rss.rs | rss · Atom vs RSS, CDATA, XHTML and inherited base URLs |
| P3-2 web | html · `HtmlConverter` | html.rs | html · `convert_string`, link escaping, checkboxes, data URIs and recursion |
| P3-5 containers | zip · `ZipConverter` | zip_archive.rs | zip · member headers, recursive dispatch, unsupported codecs and cumulative limits |
| P3-1 web | plain_text · `PlainTextConverter` | plain_text.rs | module_misc · charset overrides, late Unicode and undecodable input |

The web drafts `json.rs` and `xml.rs` have no dedicated upstream classes.
Preserve raw text for JSON, JSONL and generic text XML after normal decoding
and normalization. Check that notebooks and feeds still win. Share rendering
tests for `_markdownify.py`, `converter_utils/docx/`, `converter_utils/_xlsx_images.py`
and `converter_utils/_pdf.py` with their callers. Keep optional media and cloud
integrations out of the default pure-Rust dependency path.

## P4-1 · CLI and related packages

Map `$src/__main__.py` to `crates/markitfast-cli/src/main.rs`. Compare
`test_cli_misc.py` and `test_cli_vectors.py` for both stdin and file paths.

- `_StdinReader`, `main` — bound stdin, apply `-x`, `-m`, `-c` to both sources,
  and match help, `-v`, `-p`, `--list-plugins` and `--keep-data-uris`.
- Check every alias and environment default for `-d`, `-e`, `--docintel-*`,
  `--use-cu`, `--use-content-understanding` and `--cu-*`. Mock service calls.
- `_handle_output`, `_exit_with_error` — compare exact stdout, stderr, exit
  status and UTF-8 `-o` file bytes, including trailing newlines.
- Use sibling packages `markitdown-sample-plugin` and `markitdown-ocr` for
  plugin checks. Track `markitdown-mcp`'s `convert_to_markdown(uri)` under P7-1.

## P4-3 and P6-1 · Evidence before sign-off

Use the [pinned compatibility check](../tests/upstream/README.md) from the
integrated checkout. Run `python -I tests/upstream/check.py` in the dedicated
candidate environment. The runner builds the wheel and supplies the import
namespace. Fix gaps in the port, leaving the upstream files, hashes and
1,366 expected case IDs unchanged.

1. Use separate reference and candidate environments. Compare exports and
   `inspect.signature` first. Run identical inputs and options through both.
   Compare exact Markdown, title, warnings, error types, attempts and cursor
   positions. Include empty, malformed, mislabelled and limit-boundary inputs.
2. Run the unchanged upstream suite against the candidate. There are 19 test
   modules and 487 test functions before parametrization. Check import origins
   and CLI paths so the reference cannot accidentally pass for the candidate.
   Tests import `markitdown` and private submodules such as `_archive` and
   `converters._pdf_converter`. Record missing imports and collection failures
   as gaps. Skipped cases keep the full compatibility check red.
3. Report collected, passed, failed and skipped cases with reasons. Separate
   network or credential prerequisites from implementation gaps. For each
   difference, save a reproducer, expected and actual output and board ID.
   Keep original golden files unchanged.
4. Run [repository checks](../AGENTS.md) and the [benchmark harness](../benchmarks/README.md)
   on the integrated commit. Report exact differences separately from the 95%
   quality threshold, PDF table accuracy and matched speed targets of 10× per
   format and 20× for DOCX, PPTX and XLSX.
