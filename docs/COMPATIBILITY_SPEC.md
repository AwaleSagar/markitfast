# MarkItDown Compatibility Specification

Actionable interface and output contract pinned to **Microsoft MarkItDown `v0.1.10`**
(`markitdown[all]==0.1.10`, upstream commit `06dd724d5ea980f03a25de87a02f5d25c68addd3`).
See [benchmarks/REFERENCE.md](../benchmarks/REFERENCE.md) for locked dependencies and the
upstream MIT license notice.

This specification is the contract for `markitfast-core`, `markitfast-cli`, and
`markitfast-py`.

---

## 1. Public Python API (`markitdown` -> `markitfast`)

### 1.1 Top-Level Exports (`__all__`)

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

### 1.2 `StreamInfo`

Frozen, keyword-only dataclass (`@dataclass(kw_only=True, frozen=True)`):

| Field | Type | Default | Source / Meaning |
|---|---|---|---|
| `mimetype` | `Optional[str]` | `None` | MIME type (e.g. `"text/csv"`) |
| `extension` | `Optional[str]` | `None` | Lower-case extension with leading dot (e.g. `".csv"`) |
| `charset` | `Optional[str]` | `None` | Canonical charset name (e.g. `"utf-8"`, `"cp932"`) |
| `filename` | `Optional[str]` | `None` | Basename from local path, URL, or `Content-Disposition` |
| `local_path` | `Optional[str]` | `None` | Local filesystem path (if read from disk) |
| `url` | `Optional[str]` | `None` | Source URL (needed by Wikipedia, YouTube, Bing SERP, RSS `xml:base`) |

Method:
- `copy_and_update(self, *args: StreamInfo, **kwargs) -> StreamInfo`: copies fields, overlays
  all non-`None` fields from positional `StreamInfo` args in order, then applies `kwargs`
  (including explicit `None` values).

> **Core Rust mapping note (`@integrator`):** `markitfast_core::StreamInfo` currently has
> `extension`, `mimetype`, `filename`, `charset`. Adding `local_path: Option<String>` and
> `url: Option<String>` is **required** for `ZipConverter` (prefers `url or local_path or filename`),
> `WikipediaConverter`, `YouTubeConverter`, `BingSerpConverter`, and `RssConverter` (`xml:base`).

### 1.3 `DocumentConverterResult`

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

### 1.4 `DocumentConverter` (Base Class for Built-ins & Plugins)

```python
class DocumentConverter:
    def accepts(self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any) -> bool: ...
    def convert(self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any) -> DocumentConverterResult: ...
```

**Stream position invariant**: `accepts()` MUST restore `file_stream.tell()` before returning
(`_convert_with_context` asserts `cur_pos == file_stream.tell()`). After every `convert()`
attempt (success or failure), `MarkItDown` seeks back to `cur_pos` before trying the next
converter.

### 1.5 Resource Limit Dataclasses (New in v0.1.10)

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

### 1.6 Exceptions

```text
Exception
└── MarkItDownException
    ├── ResourceLimitExceeded         # Terminal: NEVER falls back to another converter
    │   └── ArchiveLimitExceeded      # Terminal: ZIP bomb / ratio / depth / entry / codec violation
    ├── MissingDependencyException    # Non-fatal during dispatch; bubbles up via FileConversionException if nothing succeeds
    ├── UnsupportedFormatException    # No converter accepted the stream
    └── FileConversionException       # One or more converters accepted & failed; holds `.attempts: Optional[List[FailedConversionAttempt]]`
```

`FailedConversionAttempt(converter: Any, exc_info: Optional[tuple] = None)` records each
failed attempt. Note: `ResourceLimitExceeded` (including `ArchiveLimitExceeded`) is re-raised
immediately out of `_convert_with_context` without falling back to generic converters.

### 1.7 `MarkItDown` Class

#### Constructor

```python
MarkItDown(
    *,
    enable_builtins: Optional[bool] = None,   # None or True -> enables built-ins
    enable_plugins: Optional[bool] = None,    # Default False/None -> plugins disabled
    archive_limits: Optional[ArchiveLimits] = None,
    pdf_limits: Optional[PdfLimits] = None,
    **kwargs,
)
```

Recognized `**kwargs` in `__init__` / `enable_builtins`:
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

#### Conversion Methods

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

#### Plugin & Converter Registration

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
- **Global post-processing** applied to EVERY successful `DocumentConverterResult`:
  ```python
  res.text_content = "\n".join(line.rstrip() for line in re.split(r"\r?\n", res.text_content))
  res.text_content = re.sub(r"\n{3,}", "\n\n", res.text_content)
  ```
  (Normalizes CRLF to LF, strips trailing whitespace on every line, collapses 3+ blank lines to `\n\n`.)

---

## 2. CLI Contract (`markitdown` -> `markitfast`)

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

**Stdout / File output & Exit codes**:
- Writing to `-o <path>`: writes `result.markdown` verbatim as UTF-8.
- Writing to stdout: `print(result.markdown)` (i.e. appends one trailing `\n`, replacing unencodable chars if stdout encoding isn't UTF-8).
- Exit codes:
  - `0`: success, `--version`, `--help`, `--list-plugins`.
  - `2`: invalid CLI arguments or mutually exclusive flags (`argparse` / `clap` usage error).
  - `1`: validation errors (invalid `-m`/`-c`, missing endpoint, missing filename with `-d`) or conversion errors.

---

## 3. Built-in Converter Registry & Priority Order

In `enable_builtins()`, converters are registered via `insert(0, ...)`. After stable sorting
by ascending `priority`, the **exact effective evaluation order** is:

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

**CRITICAL NOTE on JSON and non-RSS XML**:
Upstream MarkItDown `v0.1.10` has **no dedicated JSON or generic XML converter**.
- `.json` / `.jsonl` and non-feed `.xml` (detected by Magika as text with a charset) are
  handled by `PlainTextConverter` and returned **verbatim** as text (not wrapped in code
  fences or converted to tables).
- `test_module_vectors.py` tests `test.json` and `json_late_non_ascii.json` expecting raw
  JSON keys/values like `'"notes": "Late Unicode: café, 日本語, 😀"'`!
- Therefore, for drop-in compatibility, JSON and non-feed XML should preserve raw text
  (or cleanly decode UTF-8/charset and preserve the exact keys/values verbatim without
  destroying JSON syntax).

---

## 4. Per-Format Markdown Output Conventions

### 4.1 Plain Text (`.txt`, `.md`, `.json`, `.jsonl`, generic `.xml`, `text/*`)
- Decodes with `stream_info.charset` if present, otherwise auto-detects charset (fallback UTF-8 lossy).
- Outputs decoded text verbatim (`title=None`), subject to global trailing-space & blank-line normalization.

### 4.2 CSV (`.csv`)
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

### 4.3 RSS 2.0 & Atom 1.0 (`.rss`, `.atom`, feed `.xml`)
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

### 4.4 HTML (`.html`, `.htm`)
- Strips `<script>` and `<style>` elements completely.
- Converts `<body>` if present, otherwise entire document; `title = soup.title.string` (if `<title>` exists).
- `_CustomMarkdownify` rules:
  - ATX headings (`#`, `##`, ..., `######`) with leading newline.
  - Links (`<a>`): drops links whose scheme is non-empty and not in `{"http", "https", "file"}` (e.g. `javascript:` -> plain link text only); percent-encodes path while preserving existing `%HH`; emits `[text](href)` or `[text](href "title")`, or `<href>` autolink when text equals href and no title. Links inside `<pre>` emit plain text.
  - Images (`<img>`): uses `data-src` if `src` is empty or is a `data:` URI (when `keep_data_uris=False`). Replaces newlines in `alt` with spaces. When `src` starts with `data:` and `keep_data_uris=False`, truncates at first comma: `src.split(",")[0] + "..."` (e.g. `data:image/png;base64...`). Emits `![alt](src)` or `![alt](src "title")`.
  - Checkboxes (`<input type="checkbox">`): `[x] ` if `checked`, else `[ ] `.
  - Underline (`<u>`): `<u>text</u>`. Strikethrough (`<s>`, `<del>`, `<strike>`): `~~text~~`.
  - Unordered lists use `* ` (markdownify default); blockquotes `> `; fenced code blocks ```` ``` ````; GFM tables.
  - Deep nesting fallback: if nesting limit exceeded and `strict=False`, falls back to plain-text extraction instead of crashing.
  - Output is `.strip()`ped.

### 4.5 Wikipedia (`WikipediaConverter`)
- Triggers ONLY on HTML with URL matching `^https?://[a-zA-Z]{2,3}(\.m)?\.wikipedia\.org/`.
- Strips `<script>` and `<style>`.
- Main content extracted from `<div id="mw-content-text">` (omitting navigation/sidebars).
- `main_title`: text of `<span class="mw-page-title-main">` or `<h1 id="firstHeading">`, else `<title>`.
- Output: `# {main_title}\n\n` + converted `mw-content-text` (or full document if `mw-content-text` absent), `title=main_title`.

### 4.6 DOCX (`.docx`)
- Pre-processing: fixes ZIP central-directory/local-header filename casing mismatches; maps `<w:dstrike>` to `<w:strike>`; converts OMML equations (`<m:oMath>` -> `$latex$`, `<m:oMathPara>` -> `$$latex$$`); repairs missing `w:type` / `w:styleId` in `word/styles.xml`.
- Converts to semantic HTML (preserving headings, bold/italic/underline `<u>`/strikethrough, ordered & unordered lists, tables, hyperlinks, footnotes/endnotes, embedded images as `data:<mime>;base64,...`), then converts HTML via `HtmlConverter`.
- Respects `keep_data_uris` (default `False` truncates image data URIs to `data:image/png;base64...`) and `style_map`. `title=None`.

### 4.7 PPTX (`.pptx`)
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

### 4.8 XLSX (`.xlsx`) & XLS (`.xls`)
- Iterates all sheets in workbook order:
  ```markdown
  ## SheetName
  | ColA | ColB |
  | --- | --- |
  | 1 | 2 |

  ## Sheet2
  ...
  ```
- Each sheet rendered via DataFrame/table conversion (first row as header; empty cells rendered as `NaN` in pandas, though empty cells or clean values should match cleanly — see scorer notes).
- XLSX repairs legacy `<sheetView showZeroes=...>` attribute to `showZeros=...`.
- Enforces `ArchiveLimits` on XLSX. `title=None`.

### 4.9 EPUB (`.epub`)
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

### 4.10 Jupyter Notebook (`.ipynb`)
- Accepts `.ipynb` or `application/json` containing `"nbformat"` and `"nbformat_minor"`.
- Strips UTF-8 BOM before JSON parsing.
- Per cell in `cells`:
  - `markdown`: `"".join(source)` verbatim; first line starting with `"# "` sets `title` if not yet set.
  - `code`: ```` ```python\n{"".join(source)}\n``` ```` (note: cell outputs are NOT included in upstream MarkItDown).
  - `raw`: ```` ```\n{"".join(source)}\n``` ````.
- Cells joined by `\n\n`. `title = metadata.get("title", first_h1_title)`.

### 4.11 Recursive ZIP (`.zip`)
- Header line: ``Content from the zip file `{file_path}`:\n\n`` where `file_path = url or local_path or filename or "(unknown)"`.
- Iterates all entries in archive order; skips entries using unsupported compression or whose recursive conversion raises `UnsupportedFormatException` or `FileConversionException`.
- Appends:
  ```markdown
  ## File: path/inside/archive.ext

  <converted markdown>
  ```
- Enforces cumulative `ArchiveLimits` (`max_total_bytes`, `max_member_bytes`, `max_entries`, `max_depth`, `max_compression_ratio`); `ArchiveLimitExceeded` is terminal and propagates out.
- Drops outer `file_extension` / `url` kwargs when converting inner members. `title=None`.

### 4.12 Outlook MSG (`.msg`)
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

### 4.13 PDF (`.pdf`)
- Rejects streams with ZIP magic bytes (`PK\x03\x04`, `PK\x05\x06`, `PK\x07\x08`).
- Enforces `PdfLimits` (`max_input_bytes`, `max_chars_per_page`, `max_total_chars`, `max_output_chars`).
- Upstream uses `pdfplumber` word-position column clustering for form/table pages (when >= 20% of rows align to 2+ columns) emitting padded GFM tables `| col |`, and falls back to `pdfminer.high_level.extract_text` for prose pages; merges MasterFormat partial numbering lines (`.1\nText` -> `.1 Text`).
- **markitfast differentiator**: must reach >= 95% text similarity vs upstream on prose PDFs AND achieve **higher** table cell F1 / structure accuracy on bordered and borderless table PDFs while staying >= 10x faster. `title=None`.

### 4.14 Images (`.jpg`, `.jpeg`, `.png`)
- Extracts EXIF/metadata fields (in this exact order, only present fields emitted):
  `ImageSize`, `Title`, `Caption`, `Description`, `Keywords`, `Artist`, `Author`, `DateTimeOriginal`, `CreateDate`, `GPSPosition`, each formatted as `{Field}: {Value}\n`.
  - **Note**: Upstream relies on external `exiftool`; `markitfast` extracts EXIF natively in pure Rust (`kamadak-exif` + PNG/JPEG header dimensions) without subprocesses!
- If `llm_client` and `llm_model` are provided, appends `\n# Description:\n{caption.strip()}\n`. `title=None`.

### 4.15 Audio (`.wav`, `.mp3`, `.m4a`, `.mp4`)
- Extracts metadata fields (in order, if present):
  `Title`, `Artist`, `Author`, `Band`, `Album`, `Genre`, `Track`, `DateTimeOriginal`, `CreateDate`, `NumChannels`, `SampleRate`, `AvgBytesPerSec`, `BitsPerSample`, each as `{Field}: {Value}\n`.
- If transcription is available/enabled and produces non-empty text, appends `\n\n### Audio Transcript:\n{transcript}`. `title=None`.

### 4.16 YouTube, Bing SERP, Azure DocInt & Content Understanding
- **YouTube**: `# YouTube\n\n## {title}\n\n### Video Metadata\n- **Views:** ...\n- **Keywords:** ...\n- **Runtime:** ...\n\n### Description\n...\n\n### Transcript\n...` (falls back to `HtmlConverter` if no metadata/transcript found).
- **Bing SERP**: `## A Bing search for '{query}' found the following results:\n\n` + organic `.b_algo` results with base64 `u=` redirect links decoded.
- **Azure Document Intelligence**: strips `<!--...-->` comments; prepends YAML front matter (`---`) when structured `documents[*].fields` exist.
- **Azure Content Understanding**: routes by modality to prebuilt or custom analyzer, emits Markdown with YAML front matter via `to_llm_input()`.

---

## 5. Upstream Pytest Suite Summary (`v0.1.10`)

Located at `/tmp/markitfast-upstream-markitdown/packages/markitdown/tests/` (outside git repo):
**19 test files, 487 test functions**, plus 2 shared helper modules (`_test_vectors.py`,
`_archive_helpers.py`) and 42 fixture files + 8 expected output files under `tests/test_files/`.

| Test File | Test Functions | Coverage |
|---|---:|---|
| `test_cli_misc.py` | 16 | `--version`, `--help`, invalid flags, stdin chunking/budget, `--use-cu`, `--use-docintel` |
| `test_cli_vectors.py` | 5 | CLI file, stdin, `-x`/`-m`/`-c`, `-o`, `--keep-data-uris` across `_test_vectors.py` |
| `test_csv.py` | 19 | Pipe/backslash escaping, blank-row trimming, BOM, ragged rows, CRLF, encodings |
| `test_cu.py` | 48 | Azure Content Understanding modality routing, MIME aliases, registration |
| `test_docintel.py` | 4 | Document Intelligence live/integration tests |
| `test_docintel_converter.py` | 34 | DI model ID, features, queryFields, YAML front matter serialization |
| `test_docx.py` | 57 | Headings, lists, tables, comments, OMML math -> LaTeX, style maps, ZIP casing repair, image hooks, archive limits |
| `test_epub.py` | 10 | OPF metadata, spine order, percent-encoded hrefs, archive limits |
| `test_html.py` | 21 | Links, `javascript:` stripping, `data-src`, `keep_data_uris`, checkboxes, `<u>`/`<strike>`, recursion fallback, Wikipedia |
| `test_image.py` | 8 | ExifTool version check, metadata fields, LLM captioning |
| `test_module_misc.py` | 49 | `StreamInfo.copy_and_update`, `data:`/`file:` URIs, `Content-Disposition`, charset sampling, archive/ZIP limits, thread safety, plugins, IPYNB, audio |
| `test_module_vectors.py` | 9 | `convert`, `convert_local`, `convert_stream`, `convert_uri` (`file:`, `data:`, `http:`), `keep_data_uris` across 23 `GENERAL_TEST_VECTORS` + 2 `DATA_URI_TEST_VECTORS` |
| `test_outlook_msg.py` | 19 | Unicode `001F` & ANSI `001E` streams, code pages (CP1252, CP1251, ISO-2022-JP), headers, body |
| `test_pdf.py` | 53 | Plain prose, bordered/borderless tables/forms, MasterFormat partial numbering, ZIP rejection, `PdfLimits` |
| `test_pptx.py` | 35 | Slide numbers, shape ordering, empty runs, tables, charts, SVG blips, notes, LLM captions, image hooks |
| `test_rss.py` | 41 | RSS 2.0 & Atom 1.0, `content:encoded`, CDATA, `xml:base`, plain vs HTML/XHTML content, deep nesting |
| `test_xlsx.py` | 21 | Multi-sheet XLSX, `showZeroes` repair, XLS boundary, image hooks, archive limits |
| `test_youtube.py` | 6 | URL ID parsing (`watch`, `shorts`, `embed`, `youtu.be`), metadata, transcripts, HTML fallback |
| `test_zip.py` | 32 | Recursive ZIP, member headers, unsupported compression skipping, bomb/ratio/depth/entry/total limits |
| **Total** | **487** | **Full upstream compatibility target for Phase 4 (`markitfast-py`)** |
