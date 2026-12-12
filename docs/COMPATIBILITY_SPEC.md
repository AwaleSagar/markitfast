# MarkItDown compatibility specification

This is the behavior of [Microsoft MarkItDown v0.1.10](https://github.com/microsoft/markitdown/tree/v0.1.10/packages/markitdown),
the target for the Rust port. For the features available in markitfast today,
see the [usage guide](USAGE.md). The [reference record](../benchmarks/REFERENCE.md)
identifies the upstream commit, environment, and license.

| Question | Start with |
|---|---|
| Which Python calls and errors must match? | [Python API](#python-api) |
| How should the CLI behave? | [Command line](#command-line) |
| Which converter handles an input? | [Converter priority](#converter-priority) |
| What Markdown and title should a file produce? | [Output by format](#output-by-format) |
| Which cases does upstream test? | [Upstream tests](#upstream-tests) |

## Python API

### Package exports

```python
__all__ = [
    "__version__",
    "MarkItDown",
    "DocumentConverter",
    "DocumentConverterResult",
    "MarkItDownException",
    "ResourceLimitExceeded",
    "ArchiveLimits",
    "PdfLimits",
    "ArchiveLimitExceeded",
    "MissingDependencyException",
    "FailedConversionAttempt",
    "FileConversionException",
    "UnsupportedFormatException",
    "StreamInfo",
    "PRIORITY_SPECIFIC_FILE_FORMAT",  # 0.0
    "PRIORITY_GENERIC_FILE_FORMAT",   # 10.0
]
```

### StreamInfo

`StreamInfo` is a frozen dataclass with keyword-only fields.

| Field | Type | Default | Source / Meaning |
|---|---|---|---|
| `mimetype` | `Optional[str]` | `None` | MIME type (e.g. `"text/csv"`) |
| `extension` | `Optional[str]` | `None` | Lower-case extension with leading dot (e.g. `".csv"`) |
| `charset` | `Optional[str]` | `None` | Canonical charset name (e.g. `"utf-8"`, `"cp932"`) |
| `filename` | `Optional[str]` | `None` | Basename from local path, URL, or `Content-Disposition` |
| `local_path` | `Optional[str]` | `None` | Local filesystem path (if read from disk) |
| `url` | `Optional[str]` | `None` | Source URL (needed by Wikipedia, YouTube, Bing SERP, RSS `xml:base`) |

`copy_and_update(*args, **kwargs)` creates a copy. It overlays the non-null
fields of each positional `StreamInfo` in order, then applies keyword
arguments, including explicit `None` values.

The [Rust type](../crates/markitfast-core/src/converter.rs) has all six
fields. ZIP uses the URL, local path, or filename for its heading. The URL
also selects site-specific HTML converters and helps resolve feed links.

### DocumentConverterResult

```python
class DocumentConverterResult:
    def __init__(self, markdown: str, *, title: Optional[str] = None):
        self.markdown: str = markdown
        self.title: Optional[str] = title

    @property
    def text_content(self) -> str: ...        # Soft-deprecated alias for markdown
    @text_content.setter
    def text_content(self, markdown: str): ...
    def __str__(self) -> str: return self.markdown
```

### DocumentConverter

```python
class DocumentConverter:
    def accepts(self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any) -> bool: ...
    def convert(self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any) -> DocumentConverterResult: ...
```

`accepts()` must restore the stream position before returning. Upstream
asserts that `file_stream.tell()` is unchanged. After each `convert()`
attempt, including a failed one, it seeks back to the saved position.

### Resource limits

- **`ArchiveLimits`** (frozen dataclass, all positive ints except `ratio_grace_bytes >= 0` and
  finite `max_compression_ratio >= 1`):
  - `max_member_bytes: int = 32 * 1024 * 1024` (32 MiB)
  - `max_total_bytes: int = 128 * 1024 * 1024` (128 MiB, cumulative across nested archives & repeated reads)
  - `max_entries: int = 10_000`
  - `max_depth: int = 16`
  - `max_compression_ratio: float = 100.0`
  - `ratio_grace_bytes: int = 1024 * 1024` (1 MiB)
  - Only `ZIP_STORED` (0) and `ZIP_DEFLATED` (8) are read; other codecs raise
    `ArchiveLimitExceeded` (or `UnsupportedFormatException` in generic `ZipConverter` so
    individual members are skipped).
- **`PdfLimits`** (frozen dataclass, all positive ints):
  - `max_input_bytes: int = 128 * 1024 * 1024` (128 MiB)
  - `max_chars_per_page: int = 100_000`
  - `max_total_chars: int = 2_000_000`
  - `max_output_chars: int = 10_000_000`

### Exceptions

```text
Exception
└── MarkItDownException
    ├── ResourceLimitExceeded
    │   └── ArchiveLimitExceeded
    ├── MissingDependencyException
    ├── UnsupportedFormatException
    └── FileConversionException
```

- `ResourceLimitExceeded` stops dispatch immediately. Archive size, ratio,
  depth, entry count, and codec violations can raise `ArchiveLimitExceeded`.
- `UnsupportedFormatException` means no converter accepted the stream.
- `FileConversionException` means at least one converter accepted the stream
  but all attempts failed. A missing dependency can cause one such attempt.
  Dispatch may still try another converter.
- The `attempts` attribute is an optional list of
  `FailedConversionAttempt(converter: Any, exc_info: Optional[tuple] = None)`.

### MarkItDown

#### Constructor

```python
class MarkItDown:
    def __init__(
        self,
        *,
        enable_builtins: Optional[bool] = None,
        enable_plugins: Optional[bool] = None,
        archive_limits: Optional[ArchiveLimits] = None,
        pdf_limits: Optional[PdfLimits] = None,
        **kwargs,
    ): ...
```

Built-in converters are enabled by default. Plugins require explicit opt-in.
The constructor and `enable_builtins` recognize the following options.

- `requests_session: requests.Session` (default creates one with
  `Accept: text/markdown, text/html;q=0.9, text/plain;q=0.8, */*;q=0.1`)
- `llm_client: Any` (OpenAI-compatible client with `.chat.completions.create(model=..., messages=...)`)
- `llm_model: Optional[str]`
- `llm_prompt: Optional[str]` (defaults to `"Write a detailed caption for this image."`)
- `exiftool_path: Optional[str]` (falls back to `$EXIFTOOL_PATH`, then well-known paths if version >= 12.24)
- `style_map: Optional[str]` (Mammoth style map string for DOCX)
- `docintel_endpoint`, `docintel_credential`, `docintel_file_types`, `docintel_api_version`,
  `docintel_model_id` (default `"prebuilt-layout"`), `docintel_features`, `docintel_query_fields`
- `cu_endpoint`, `cu_credential`, `cu_analyzer_id`, `cu_file_types`

#### Conversion methods

All accept keyword-only `stream_info: Optional[StreamInfo] = None` and `**kwargs: Any`
(including `keep_data_uris: bool = False`, `archive_limits`, `pdf_limits`, `llm_client`,
`llm_model`, `llm_prompt`, `style_map`, `exiftool_path`, `strict`, `language`,
`youtube_transcript_languages`):

1. `convert(self, source: Union[str, requests.Response, Path, BinaryIO], *, stream_info=None, **kwargs) -> DocumentConverterResult`
   - `str`: parses scheme; if `http`, `https`, `file`, or `data` -> `convert_uri` (renames deprecated `url=` kwarg to `mock_url=`); else `convert_local`.
   - `pathlib.Path` -> `convert_local`.
   - `requests.Response` -> `convert_response`.
   - Binary stream (`hasattr(source, "read")` and NOT `io.TextIOBase`) -> `convert_stream`.
   - Otherwise raises `TypeError`.
2. `convert_local(self, path: Union[str, Path], *, stream_info=None, file_extension=None, url=None, **kwargs) -> DocumentConverterResult`
   - Base `StreamInfo(local_path=str(path), extension=splitext(path)[1], filename=basename(path))`,
     updated by `stream_info`, then deprecated `file_extension`, then deprecated `url`.
3. `convert_stream(self, stream: BinaryIO, *, stream_info=None, file_extension=None, url=None, **kwargs) -> DocumentConverterResult`
   - If `not stream.seekable()`, buffers in 64 KiB chunks into `io.BytesIO` while guarding
     recognized PDFs with `PdfInputGuard`.
4. `convert_uri(self, uri: str, *, stream_info=None, file_extension=None, mock_url=None, **kwargs) -> DocumentConverterResult`
   - Supports `file:` (rejects UNC/Windows device paths and non-localhost netloc -> `ValueError`),
     `data:` (percent-encoded or `;base64`, parses mimetype & `charset`), `http:`/`https:`
     (streams via `self._requests_session.get(uri, stream=True)` + `raise_for_status()` -> `convert_response`).
   - Unsupported schemes raise `ValueError`.
5. `convert_url(...)` — alias for `convert_uri(...)`.
6. `convert_response(self, response: requests.Response, *, stream_info=None, file_extension=None, url=None, **kwargs) -> DocumentConverterResult`
   - Extracts `mimetype`/`charset` from `Content-Type`, `filename`/`extension` from
     `Content-Disposition` (RFC 2231 aware) or URL path, sets `url=response.url`, buffers
     in 64 KiB chunks with `PdfInputGuard`.

#### Plugins and converter registration

- Entry point group: `importlib.metadata.entry_points(group="markitdown.plugin")`.
- Each loaded plugin module exposes `register_converters(markitdown: MarkItDown, **kwargs) -> None`.
- `enable_builtins(**kwargs)` / `enable_plugins(**kwargs)` warn (`RuntimeWarning`) if called twice.
- `register_converter(self, converter: DocumentConverter, *, priority: float = PRIORITY_SPECIFIC_FILE_FORMAT)`:
  inserts at **index 0** of `self._converters` (`LIFO`).
- Deprecated alias: `register_page_converter(converter)` (emits `DeprecationWarning`).
- At conversion time: `sorted(self._converters, key=lambda x: x.priority)` (Python Timsort is
  stable). Lower `priority` runs first; within equal priority, **most recently registered
  converter runs first**.
- Dispatch tries each `StreamInfo` in `stream_info_guesses + [StreamInfo()]` in outer loop,
  and sorted converters in inner loop.
- Upstream normalizes each successful result before returning it.
  ```python
  res.text_content = "\n".join(line.rstrip() for line in re.split(r"\r?\n", res.text_content))
  res.text_content = re.sub(r"\n{3,}", "\n\n", res.text_content)
  ```
  This converts CRLF to LF, strips trailing whitespace on each line, and caps runs of newlines at two.

---

## Command line

These flags belong to the reference CLI. See [markitfast options](USAGE.md#command-line) for the current binary.

| Flag | Long form(s) | Arg | Default / Env | Behavior |
|---|---|---|---|---|
| `-v` | `--version` | none | — | Prints `<prog> <version>` and exits `0` |
| `-o` | `--output` | path | stdout | Writes `result.markdown` as UTF-8 (no extra newline) |
| `-x` | `--extension` | str | `None` | Extension hint; trimmed, lowercased, leading `.` ensured |
| `-m` | `--mime-type` | str | `None` | MIME hint; must contain exactly one `/` else exit `1` |
| `-c` | `--charset` | str | `None` | Charset hint; validated via `codecs.lookup`, else exit `1` |
| `-d` | `--use-docintel` | flag | `False` | Mutually exclusive with `--use-cu`; requires `-e` & `filename` |
| — | `--use-cu`, `--use-content-understanding` | flag | `False` | Mutually exclusive with `-d`; requires `--cu-endpoint` |
| `-e` | `--endpoint` | str | `$MARKITDOWN_DOCINTEL_ENDPOINT` | Document Intelligence endpoint |
| — | `--cu-endpoint` | str | `$MARKITDOWN_CU_ENDPOINT` | Content Understanding endpoint |
| — | `--cu-analyzer` | str | `None` | Content Understanding analyzer ID |
| — | `--cu-file-types` | str | `None` | Comma-separated CU file types; invalid value exits `1` |
| — | `--docintel-model-id` | str | `None` | DI model ID (defaults to `prebuilt-layout`) |
| — | `--docintel-query-fields` | str | `None` | Comma-separated DI query fields |
| — | `--docintel-features` | str | `None` | Comma-separated DI features or `none` |
| `-p` | `--use-plugins` | flag | `False` | Sets `enable_plugins=True` |
| — | `--list-plugins` | flag | `False` | Lists `markitdown.plugin` entry points and exits `0` |
| — | `--keep-data-uris` | flag | `False` | Passes `keep_data_uris=True` to conversion |
| positional | `filename` | optional | stdin | If omitted, reads binary stdin in bounded 64 KiB chunks |

### Output and exit codes

With `-o`, the reference writes `result.markdown` as UTF-8 without adding
a newline. On stdout, `print(result.markdown)` adds a newline and replaces
characters that the output encoding cannot represent.

| Exit code | Meaning |
|---|---|
| `0` | Successful conversion, help, version, or plugin listing |
| `1` | Conversion failure or invalid settings, such as a missing endpoint, invalid MIME type, invalid charset, or missing filename with `-d` |
| `2` | Argument parsing error, including mutually exclusive flags |

## Converter priority

Upstream prepends new converters and sorts by ascending priority. At a given
priority it tries the most recently registered converter first. The first two
entries below require explicit service endpoints.

| Order | Converter | Priority | Accepted Extensions / MIME / Conditions |
|---:|---|---:|---|
| 1 | `ContentUnderstandingConverter` *(if `cu_endpoint` set)* | `0.0` | Configured `ContentUnderstandingFileType` set |
| 2 | `DocumentIntelligenceConverter` *(if `docintel_endpoint` set)* | `0.0` | Configured `DocumentIntelligenceFileType` set |
| 3 | `CsvConverter` | `0.0` | `.csv`; `text/csv`, `application/csv` |
| 4 | `EpubConverter` | `0.0` | `.epub`; `application/epub`, `application/epub+zip`, `application/x-epub+zip` |
| 5 | `OutlookMsgConverter` | `0.0` | `.msg`; `application/vnd.ms-outlook`; OR OLE probe containing `__properties_version1.0` & `__recip_version1.0_#00000000` |
| 6 | `PdfConverter` | `0.0` | `.pdf`; `application/pdf`, `application/x-pdf` (rejects ZIP signature `PK\x03\x04`/`05\x06`/`07\x08`) |
| 7 | `IpynbConverter` | `0.0` | `.ipynb`; OR `application/json` whose text contains `"nbformat"` and `"nbformat_minor"` |
| 8 | `ImageConverter` | `0.0` | `.jpg`, `.jpeg`, `.png`; `image/jpeg`, `image/png` |
| 9 | `AudioConverter` | `0.0` | `.wav`, `.mp3`, `.m4a`, `.mp4`; `audio/x-wav`, `audio/mpeg`, `video/mp4` |
| 10 | `PptxConverter` | `0.0` | `.pptx`; `application/vnd.openxmlformats-officedocument.presentationml` |
| 11 | `XlsConverter` | `0.0` | `.xls`; `application/vnd.ms-excel`, `application/excel` |
| 12 | `XlsxConverter` | `0.0` | `.xlsx`; `application/vnd.openxmlformats-officedocument.spreadsheetml.sheet` |
| 13 | `DocxConverter` | `0.0` | `.docx`; `application/vnd.openxmlformats-officedocument.wordprocessingml.document` |
| 14 | `BingSerpConverter` | `0.0` | HTML + URL matches `^https://www\.bing\.com/search\?q=` |
| 15 | `YouTubeConverter` | `0.0` | HTML + URL has YouTube video ID (`youtube.com/watch?v=`, `/shorts/`, `/embed/`, `youtu.be/`) |
| 16 | `WikipediaConverter` | `0.0` | HTML + URL matches `^https?://[a-zA-Z]{2,3}(\.m)?\.wikipedia\.org/` |
| 17 | `RssConverter` | `0.0` | `.rss`, `.atom`; `application/rss*`, `application/atom*`; OR `.xml`/`text/xml`/`application/xml` whose root is `<rss>` or Atom `<feed>` with `<entry>` |
| 18 | `HtmlConverter` | `10.0` | `.html`, `.htm`; `text/html`, `application/xhtml` |
| 19 | `ZipConverter` | `10.0` | `.zip`; `application/zip` |
| 20 | `PlainTextConverter` | `10.0` | Any non-`None` `charset`, OR `.txt`, `.text`, `.md`, `.markdown`, `.json`, `.jsonl`, OR `text/*`, `application/json`, `application/markdown` |

### JSON and generic XML

Upstream uses `PlainTextConverter` for JSON, JSON Lines, and non-feed XML
recognized as text. Preserve the original syntax and Unicode content through
decoding and whitespace normalization. Avoid adding tables or code fences.
The port has dedicated JSON and XML converters, so test that notebooks
and feeds still take precedence. Check `json_late_non_ascii.json` for
characters beyond the initial charset sample.

## Output by format

[Text](#plain-text) · [JSON and XML](#json-and-generic-xml) · [CSV](#csv) · [RSS and Atom](#rss-and-atom) · [HTML](#html) · [Wikipedia](#wikipedia)

[DOCX](#docx) · [PPTX](#pptx) · [XLSX and XLS](#xlsx-and-xls) · [EPUB](#epub) · [Jupyter](#jupyter-notebooks) · [ZIP](#recursive-zip) · [MSG](#outlook-msg)

[PDF](#pdf) · [Images](#images) · [Audio](#audio) · [Web and cloud services](#web-and-cloud-services)

### Plain text

- Decodes with `stream_info.charset` if present, otherwise auto-detects charset (fallback UTF-8 lossy).
- Outputs decoded text verbatim (`title=None`), subject to global trailing-space & blank-line normalization.

### CSV

- Decodes via `charset` or auto-detection; strips leading UTF-8 BOM (`\ufeff`).
- Trims leading empty rows, trailing empty rows, and empty rows immediately following header row.
- Empty file or blank-only rows -> `markdown=""`.
- Pads ragged rows with `""` to `max(len(row))`.
- Escaping per cell:
  - Pipe `|` escaped with `\|`, doubling any immediately preceding backslashes (`\\|` -> `\\\\\|`).
  - `\r\n`, `\n`, `\r` replaced by single space `" "`.
- Output format (`title=None`):
  ```markdown
  | col1 | col2 |
  | --- | --- |
  | val1 | val2 |
  ```

### RSS and Atom

- **RSS 2.0** (`<rss><channel>...`):
  - `title = channel/title` (whitespace flattened).
  - `# {channel_title}\n` (if present), `{channel_description}\n` (if present).
  - Per `<item>`:
    - `\n## {item_title}\n` (if present)
    - `Published on: {pubDate}\n` (if present)
    - Body from `description` and `content:encoded` (HTML parsed + relative links resolved via `xml:base` / `stream_info.url` + converted via `_CustomMarkdownify`), joined with `\n\n`.
- **Atom 1.0** (`<feed>` with at least one `<entry>`):
  - `title = feed/title` (flattened, HTML tags stripped if `type="html"/"xhtml"`).
  - `# {title}\n`, `{subtitle}\n` (if present).
  - Per `<entry>`:
    - `\n## {entry_title}\n` (if present)
    - `Updated on: {updated}\n` (if present)
    - Body from `summary` and `content` (`text` emitted verbatim after dedent; `html`/`xhtml` converted via `_CustomMarkdownify` with `xml:base` resolution; binary skipped), joined with `\n\n`.

### HTML

Remove `<script>` and `<style>` elements. Convert the body when present,
otherwise the whole document. Use `soup.title.string` for the title when
available and trim whitespace around the final Markdown.

`_CustomMarkdownify` handles inline content as follows.

- **Links.** Keep relative links and the `http`, `https`, and `file` schemes.
  For other schemes and links inside `<pre>`, keep only the text. Percent-encode
  paths while preserving existing `%HH` escapes. Emit `[text](href)` or
  `[text](href "title")`. If the text equals the URL and there is no title,
  emit `<href>`.
- **Images.** Use `data-src` when available if `src` is empty or contains a
  data URI with `keep_data_uris=False`. Replace newlines in alt text with
  spaces. Unless the caller requests full data URIs, replace the first comma
  and payload with `...`, as in `data:image/png;base64...`. Emit `![alt](src)`
  or `![alt](src "title")`.
- **Checkboxes.** Emit `[x] ` for checked inputs and `[ ] ` otherwise.
- **Text styling.** Keep underline as `<u>text</u>`. Convert `<s>`, `<del>`,
  and `<strike>` to `~~text~~`.

Use ATX headings with a leading newline, `* ` for unordered lists, `> ` for
blockquotes, fenced code blocks, and GitHub Flavored Markdown (GFM) tables.
If nesting exceeds the limit and `strict=False`, extract plain text.

### Wikipedia

- Triggers ONLY on HTML with URL matching `^https?://[a-zA-Z]{2,3}(\.m)?\.wikipedia\.org/`.
- Strips `<script>` and `<style>`.
- Main content extracted from `<div id="mw-content-text">` (omitting navigation/sidebars).
- `main_title`: text of `<span class="mw-page-title-main">` or `<h1 id="firstHeading">`, else `<title>`.
- Output: `# {main_title}\n\n` + converted `mw-content-text` (or full document if `mw-content-text` absent), `title=main_title`.

### DOCX

1. Repair ZIP filename case mismatches between central and local headers.
   Restore missing `w:type` and `w:styleId` attributes in `word/styles.xml`.
   Map `<w:dstrike>` to `<w:strike>`.
2. Convert Office Math equations to LaTeX. Use `$latex$` for `<m:oMath>`
   and `$$latex$$` for `<m:oMathPara>`.
3. Convert to semantic HTML using the optional `style_map`. Preserve headings,
   bold, italic, underline, strikethrough, ordered and unordered lists,
   tables, hyperlinks, footnotes, endnotes, and embedded images.
4. Pass the HTML to `HtmlConverter`. Images use `data:<mime>;base64,...`.
   The default `keep_data_uris=False` shortens these to forms such as
   `data:image/png;base64...`. Return `title=None`.

### PPTX

- Per slide (`1`-indexed):
  ```markdown
  <!-- Slide number: 1 -->
  # Slide Title
  Body text...
  ```
- Shapes sorted by `(top, left)` (treating `None` as `-inf`); group shapes recurse in `(top, left)` order.
- Slide title shape: `# {text.lstrip()}\n` (skipped if whitespace-only).
- Other text frames: `{text}\n`.
- Tables: converted to GFM Markdown table (first row as header).
- Charts:
  ```markdown
  ### Chart: <Chart Title>

  | Category | Series 1 |
  |---|---|
  | Cat A | 10 |
  ```
  (or `[unsupported chart]` if chart cannot be read).
- Pictures (including SVG blips):
  - Alt text combines optional `llm_description` + shape `descr`, falling back to `shape.name`; newlines/`[`/`]` collapsed to spaces.
  - If `keep_data_uris=True`: `![{alt}](data:{content_type};base64,{b64})`.
  - If `keep_data_uris=False`: `![{alt}]({re.sub(r"\W", "", shape.name)}.jpg)`.
- Notes slide: if `notes_text_frame.text.strip()` is non-empty, appends `\n\n### Notes:\n{notes_text}`.
- Output `.strip()`ped, `title=None`.

### XLSX and XLS

- Iterates all sheets in workbook order:
  ```markdown
  ## SheetName
  | ColA | ColB |
  | --- | --- |
  | 1 | 2 |

  ## Sheet2
  ...
  ```
- The first row supplies column headings. Compare missing values with the output from the pinned pandas and HTML conversion path.
- XLSX repairs legacy `<sheetView showZeroes=...>` attribute to `showZeros=...`.
- Enforces `ArchiveLimits` on XLSX. `title=None`.

### EPUB

- Reads `META-INF/container.xml` -> `<rootfile full-path="...">` -> OPF XML.
- Extracts Dublin Core metadata (`dc:title`, `dc:creator` as `authors`, `dc:language`, `dc:publisher`, `dc:date`, `dc:description`, `dc:identifier`).
- Prepends metadata block (only non-empty fields, in that exact order):
  ```markdown
  **Title:** Book Title
  **Authors:** Author One, Author Two
  **Language:** en
  **Publisher:** Press
  **Date:** 2024-01-01
  **Description:** Summary
  **Identifier:** urn:uuid:...
  ```
- Follows `<spine><itemref idref="..."/>` mapped through `<manifest>` (percent-decoding hrefs with fallback to raw href), converting each XHTML/HTML chapter via `HtmlConverter`.
- Joins metadata block + chapters with `\n\n`. `title=metadata["title"]`.
- Enforces `ArchiveLimits`.

### Jupyter notebooks

- Accepts `.ipynb` or `application/json` containing `"nbformat"` and `"nbformat_minor"`.
- Strips UTF-8 BOM before JSON parsing.
- Per cell in `cells`:
  - `markdown`: `"".join(source)` verbatim; first line starting with `"# "` sets `title` if not yet set.
  - `code`: ```` ```python\n{"".join(source)}\n``` ```` (note: cell outputs are NOT included in upstream MarkItDown).
  - `raw`: ```` ```\n{"".join(source)}\n``` ````.
- Cells joined by `\n\n`. `title = metadata.get("title", first_h1_title)`.

### Recursive ZIP

- Header line: ``Content from the zip file `{file_path}`:\n\n`` where `file_path = url or local_path or filename or "(unknown)"`.
- Iterates all entries in archive order; skips entries using unsupported compression or whose recursive conversion raises `UnsupportedFormatException` or `FileConversionException`.
- Appends:
  ```markdown
  ## File: path/inside/archive.ext

  <converted markdown>
  ```
- Enforces cumulative `ArchiveLimits` (`max_total_bytes`, `max_member_bytes`, `max_entries`, `max_depth`, `max_compression_ratio`); `ArchiveLimitExceeded` is terminal and propagates out.
- Drops outer `file_extension` / `url` kwargs when converting inner members. `title=None`.

### Outlook MSG

- OLE/CFB compound document (`D0 CF 11 E0 A1 B1 1A E1`); content-sniffing checks presence of `__properties_version1.0` and `__recip_version1.0_#00000000`.
- Reads MAPI properties (trying `__substg1.0_<TAG>001F` UTF-16LE first, then `__substg1.0_<TAG>001E` ANSI using `PR_MESSAGE_CODEPAGE` `0x3FFD` / `PR_INTERNET_CPID` `0x3FDE` from `__properties_version1.0`):
  - `0C1F`: `From`
  - `0E04`: `To`
  - `0037`: `Subject`
  - `1000`: Body
- Output format (`title=Subject`):
  ```markdown
  # Email Message

  **From:** sender@example.com
  **To:** recipient@example.com
  **Subject:** Subject line

  ## Content

  Email body text...
  ```

### PDF

- Reject ZIP signatures (`PK\x03\x04`, `PK\x05\x06`, `PK\x07\x08`).
- Enforce `PdfLimits` for input size, characters per page, total extracted
  characters, and output length.
- For forms and tables, use `pdfplumber` word positions to find columns.
  When at least 20% of rows align across two or more columns, emit padded
  GFM tables.
- For prose, use `pdfminer.high_level.extract_text`. Merge partial MasterFormat
  numbering lines, for example `.1\nText` becomes `.1 Text`.
- Return `title=None`. See the [release criteria](PLAN.md#release-criteria)
  for the port’s quality and speed targets.

### Images

- Extracts EXIF/metadata fields (in this exact order, only present fields emitted):
  `ImageSize`, `Title`, `Caption`, `Description`, `Keywords`, `Artist`, `Author`, `DateTimeOriginal`, `CreateDate`, `GPSPosition`, each formatted as `{Field}: {Value}\n`.
- The reference uses the external `exiftool` program. Record whether it was available when capturing metadata.
- If `llm_client` and `llm_model` are provided, appends `\n# Description:\n{caption.strip()}\n`. `title=None`.

### Audio

- Extracts metadata fields (in order, if present):
  `Title`, `Artist`, `Author`, `Band`, `Album`, `Genre`, `Track`, `DateTimeOriginal`, `CreateDate`, `NumChannels`, `SampleRate`, `AvgBytesPerSec`, `BitsPerSample`, each as `{Field}: {Value}\n`.
- If transcription is available/enabled and produces non-empty text, appends `\n\n### Audio Transcript:\n{transcript}`. `title=None`.

### Web and cloud services

- **YouTube**: `# YouTube\n\n## {title}\n\n### Video Metadata\n- **Views:** ...\n- **Keywords:** ...\n- **Runtime:** ...\n\n### Description\n...\n\n### Transcript\n...` (falls back to `HtmlConverter` if no metadata/transcript found).
- **Bing SERP**: `## A Bing search for '{query}' found the following results:\n\n` + organic `.b_algo` results with base64 `u=` redirect links decoded.
- **Azure Document Intelligence**: strips `<!--...-->` comments; prepends YAML front matter (`---`) when structured `documents[*].fields` exist.
- **Azure Content Understanding**: routes by modality to prebuilt or custom analyzer, emits Markdown with YAML front matter via `to_llm_input()`.

---

## Upstream tests

The [pinned suite](https://github.com/microsoft/markitdown/tree/06dd724d5ea980f03a25de87a02f5d25c68addd3/packages/markitdown/tests)
contains 19 test modules. Parameterization expands 487 functions to 1,366
cases with Python 3.12 and pytest 8.4.2. The `test_files/` directory contains
39 inputs, six expected outputs, and two fixture generators.

For a checkout with the locked suite, follow `tests/upstream/README.md`
and run `python -I tests/upstream/check.py` in its dedicated environment.
This checks the candidate wheel and accounts for each expected case. A
direct pytest run is useful for debugging and cannot certify compatibility.

Report failed imports, missing cases, and skips separately. Some tests
require Windows and others require POSIX. A single-platform run cannot
establish a pass for every case.

| Module | Functions | Cases | Coverage |
|---|---:|---:|---|
| `test_cli_misc.py` | 16 | 24 | `--version`, `--help`, invalid flags, stdin chunking/budget, `--use-cu`, `--use-docintel` |
| `test_cli_vectors.py` | 5 | 82 | CLI file, stdin, `-x`/`-m`/`-c`, `-o`, `--keep-data-uris` across `_test_vectors.py` |
| `test_csv.py` | 19 | 40 | Pipe/backslash escaping, blank-row trimming, BOM, ragged rows, CRLF, encodings |
| `test_cu.py` | 48 | 118 | Azure Content Understanding modality routing, MIME aliases, registration |
| `test_docintel.py` | 4 | 4 | Document Intelligence routing and client configuration |
| `test_docintel_converter.py` | 34 | 65 | DI model ID, features, queryFields, YAML front matter serialization |
| `test_docx.py` | 57 | 108 | Headings, lists, tables, comments, OMML math -> LaTeX, style maps, ZIP casing repair, image hooks, archive limits |
| `test_epub.py` | 10 | 16 | OPF metadata, spine order, percent-encoded hrefs, archive limits |
| `test_html.py` | 21 | 34 | Links, `javascript:` stripping, `data-src`, `keep_data_uris`, checkboxes, `<u>`/`<strike>`, recursion fallback, Wikipedia |
| `test_image.py` | 8 | 15 | ExifTool version check, metadata fields, LLM captioning |
| `test_module_misc.py` | 49 | 204 | `StreamInfo.copy_and_update`, `data:`/`file:` URIs, `Content-Disposition`, charset sampling, archive/ZIP limits, thread safety, plugins, IPYNB, audio |
| `test_module_vectors.py` | 9 | 165 | `convert`, `convert_local`, `convert_stream`, `convert_uri` (`file:`, `data:`, `http:`), `keep_data_uris` across 23 `GENERAL_TEST_VECTORS` + 2 `DATA_URI_TEST_VECTORS` |
| `test_outlook_msg.py` | 19 | 42 | Unicode `001F` & ANSI `001E` streams, code pages (CP1252, CP1251, ISO-2022-JP), headers, body |
| `test_pdf.py` | 53 | 122 | Plain prose, bordered/borderless tables/forms, MasterFormat partial numbering, ZIP rejection, `PdfLimits` |
| `test_pptx.py` | 35 | 49 | Slide numbers, shape ordering, empty runs, tables, charts, SVG blips, notes, LLM captions, image hooks |
| `test_rss.py` | 41 | 164 | RSS 2.0 & Atom 1.0, `content:encoded`, CDATA, `xml:base`, plain vs HTML/XHTML content, deep nesting |
| `test_xlsx.py` | 21 | 42 | Multi-sheet XLSX, `showZeroes` repair, XLS boundary, image hooks, archive limits |
| `test_youtube.py` | 6 | 25 | URL ID parsing (`watch`, `shorts`, `embed`, `youtu.be`), metadata, transcripts, HTML fallback |
| `test_zip.py` | 32 | 47 | Recursive ZIP, member headers, unsupported compression skipping, bomb/ratio/depth/entry/total limits |
| **Total** | **487** | **1,366** | **Phase 4 compatibility target** |
