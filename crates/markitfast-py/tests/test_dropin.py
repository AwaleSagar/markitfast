"""Behavior of the drop-in Python API (`MarkItDown`, registry, errors, limits).

Run after `maturin develop` in `crates/markitfast-py`:

    python -m pytest crates/markitfast-py/tests
"""

import base64
import io
import sys
import threading
import warnings
from pathlib import Path
from types import SimpleNamespace

import pytest

import markitfast
from markitfast import (
    PRIORITY_GENERIC_FILE_FORMAT,
    PRIORITY_SPECIFIC_FILE_FORMAT,
    ArchiveLimitExceeded,
    ArchiveLimits,
    DocumentConverter,
    DocumentConverterResult,
    FailedConversionAttempt,
    FileConversionException,
    MarkItDown,
    MarkItDownException,
    MissingDependencyException,
    PdfLimits,
    ResourceLimitExceeded,
    StreamInfo,
    UnsupportedFormatException,
    _markitdown,
)

FIXTURES = Path(__file__).resolve().parents[3] / "tests" / "fixtures"
CSV = b"name,age\nAlice,30\n"
CSV_MARKDOWN = "| name | age |\n| --- | --- |\n| Alice | 30 |"


class Upper(DocumentConverter):
    """Accepts `.up` and upper-cases its text."""

    def accepts(self, file_stream, stream_info, **kwargs):
        return stream_info.extension == ".up"

    def convert(self, file_stream, stream_info, **kwargs):
        return DocumentConverterResult(file_stream.read().decode().upper())


class Boom(DocumentConverter):
    def __init__(self, error=None):
        self.error = error or RuntimeError("boom")

    def accepts(self, file_stream, stream_info, **kwargs):
        return stream_info.extension == ".csv"

    def convert(self, file_stream, stream_info, **kwargs):
        raise self.error


def test_all_upstream_names_are_exported():
    expected = {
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
        "PRIORITY_SPECIFIC_FILE_FORMAT",
        "PRIORITY_GENERIC_FILE_FORMAT",
    }
    assert set(markitfast.__all__) == expected
    for name in expected:
        assert hasattr(markitfast, name)
    assert (PRIORITY_SPECIFIC_FILE_FORMAT, PRIORITY_GENERIC_FILE_FORMAT) == (0.0, 10.0)
    assert markitfast.__version__ == markitfast._markitfast.__version__


def test_exception_hierarchy():
    assert issubclass(ArchiveLimitExceeded, ResourceLimitExceeded)
    for exc in (
        ResourceLimitExceeded,
        MissingDependencyException,
        UnsupportedFormatException,
        FileConversionException,
    ):
        assert issubclass(exc, MarkItDownException)
    attempt = FailedConversionAttempt(converter=object(), exc_info=None)
    assert "provided no execution info" in str(FileConversionException(attempts=[attempt]))


def test_stream_info_overlays_in_order_and_clears_with_none():
    base = StreamInfo(extension=".a", mimetype="x/a", url="u")
    merged = base.copy_and_update(StreamInfo(extension=".b"), StreamInfo(extension=".c"))
    assert (merged.extension, merged.mimetype, merged.url) == (".c", "x/a", "u")
    assert base.copy_and_update(url=None).url is None
    with pytest.raises(Exception):
        base.extension = ".z"  # frozen


def test_result_markdown_text_content_alias_and_str():
    result = DocumentConverterResult("hi", title="t")
    result.text_content = "bye"
    assert (result.markdown, str(result), result.title) == ("bye", "bye", "t")


def test_limits_are_validated():
    with pytest.raises(ValueError):
        ArchiveLimits(max_entries=0)
    with pytest.raises(ValueError):
        ArchiveLimits(max_compression_ratio=0.5)
    with pytest.raises(ValueError):
        PdfLimits(max_input_bytes=-1)
    with pytest.raises(TypeError):
        MarkItDown(archive_limits=object())
    with pytest.raises(TypeError):
        MarkItDown(pdf_limits=object())


def test_convert_paths_streams_and_uris_agree(tmp_path):
    path = tmp_path / "people.csv"
    path.write_bytes(CSV)
    md = MarkItDown()
    expected = CSV_MARKDOWN
    assert md.convert(str(path)).markdown == expected
    assert md.convert(path).markdown == expected
    assert md.convert_local(path).markdown == expected
    assert md.convert(io.BytesIO(CSV), stream_info=StreamInfo(extension=".csv")).markdown == expected
    assert md.convert(path.as_uri()).markdown == expected
    assert md.convert("FILE://" + path.as_uri()[len("file://") :]).markdown == expected
    data = "data:text/csv;base64," + base64.b64encode(CSV).decode()
    assert md.convert(data).markdown == expected
    assert md.convert("DATA:text/csv," + CSV.decode().replace("\n", "%0A")).markdown == expected


def test_convert_rejects_bad_sources_and_uris():
    md = MarkItDown()
    with pytest.raises(TypeError):
        md.convert(42)
    with pytest.raises(TypeError):
        md.convert(io.StringIO("text"))
    with pytest.raises(ValueError, match="Unsupported file URI"):
        md.convert("file://remote-host/etc/passwd")
    with pytest.raises(ValueError, match="UNC"):
        md.convert("file://localhost//server/share/x.csv")
    with pytest.raises(ValueError, match="Unsupported URI scheme"):
        md.convert_uri("ftp://example.com/x.csv")


def test_legacy_hints_override_stream_info(tmp_path):
    path = tmp_path / "noext"
    path.write_bytes(CSV)
    md = MarkItDown()
    assert md.convert_local(path, file_extension=".csv").markdown == CSV_MARKDOWN
    result = md.convert_stream(io.BytesIO(CSV), file_extension=".csv")
    assert result.markdown == CSV_MARKDOWN


def test_stream_cursor_is_restored_and_respected():
    stream = io.BytesIO(b"junk" + CSV)
    stream.seek(4)
    md = MarkItDown()
    assert md.convert_stream(stream, stream_info=StreamInfo(extension=".csv")).markdown == CSV_MARKDOWN
    assert stream.tell() == 4

    md.register_converter(Upper())  # forces the Python dispatch loop
    stream.seek(4)
    assert md.convert_stream(stream, stream_info=StreamInfo(extension=".csv")).markdown == CSV_MARKDOWN
    assert stream.tell() == 4


class _Chunked(io.RawIOBase):
    """A nonseekable stream that records every read size."""

    def __init__(self, data, chunk=7):
        self.data, self.pos, self.chunk, self.sizes = data, 0, chunk, []

    def readable(self):
        return True

    def seekable(self):
        return False

    def read(self, size=-1):
        self.sizes.append(size)
        size = self.chunk if size is None or size < 0 else min(size, self.chunk)
        out = self.data[self.pos : self.pos + size]
        self.pos += len(out)
        return out


def test_nonseekable_streams_are_read_in_bounded_chunks():
    stream = _Chunked(CSV)
    result = MarkItDown().convert_stream(stream, stream_info=StreamInfo(extension=".csv"))
    assert result.markdown == CSV_MARKDOWN
    assert stream.sizes and all(size is not None and 0 < size <= 65536 for size in stream.sizes)


def test_nonseekable_pdf_over_limit_stops_early():
    stream = _Chunked(b"%PDF-1.7\n" + b"x" * 10_000, chunk=1000)
    md = MarkItDown(pdf_limits=PdfLimits(max_input_bytes=2048))
    with pytest.raises(ResourceLimitExceeded):
        md.convert_stream(stream, stream_info=StreamInfo(extension=".pdf"))
    assert stream.pos < 10_000


def test_registry_priority_and_recency():
    md = MarkItDown(enable_builtins=False)
    order = []

    class Marker(DocumentConverter):
        def __init__(self, name):
            self.name = name

        def accepts(self, file_stream, stream_info, **kwargs):
            order.append(self.name)
            return False

    md.register_converter(Marker("generic"), priority=PRIORITY_GENERIC_FILE_FORMAT)
    md.register_converter(Marker("first"))
    md.register_converter(Marker("second"))
    md.register_converter(Marker("late"), priority=5)
    with pytest.raises(UnsupportedFormatException):
        md.convert_stream(io.BytesIO(b"x"))
    assert order == ["second", "first", "late", "generic"] * 2  # tried for each guess + empty hint


def test_register_page_converter_is_deprecated():
    md = MarkItDown(enable_builtins=False)
    with pytest.warns(DeprecationWarning):
        md.register_page_converter(Upper())
    assert md.convert_stream(io.BytesIO(b"abc"), file_extension=".up").markdown == "ABC"


def test_plugin_converter_overrides_builtin_and_survives_repeats():
    md = MarkItDown()
    md.register_converter(Upper(), priority=PRIORITY_SPECIFIC_FILE_FORMAT - 1)
    for _ in range(3):
        assert md.convert_stream(io.BytesIO(b"abc"), file_extension=".up").markdown == "ABC"
    # Built-ins still work next to the custom converter.
    assert md.convert_stream(io.BytesIO(CSV), file_extension=".csv").markdown == CSV_MARKDOWN


def test_enable_builtins_warns_when_repeated_and_instances_are_isolated():
    md = MarkItDown(enable_builtins=False)
    with pytest.raises(UnsupportedFormatException):
        md.convert_stream(io.BytesIO(CSV), file_extension=".csv")
    md.enable_builtins()
    assert md.convert_stream(io.BytesIO(CSV), file_extension=".csv").markdown == CSV_MARKDOWN
    with pytest.warns(RuntimeWarning, match="already enabled"):
        md.enable_builtins()
    other = MarkItDown()
    other.register_converter(Upper())
    assert len(md._converters) < len(other._converters)


def test_failures_report_attempts_with_converter_identity():
    md = MarkItDown()
    boom = Boom()
    md.register_converter(boom)
    # The failing converter is recorded, then the built-in CSV converter succeeds.
    assert md.convert_stream(io.BytesIO(CSV), file_extension=".csv").markdown == CSV_MARKDOWN

    only = MarkItDown(enable_builtins=False)
    only.register_converter(boom)
    with pytest.raises(FileConversionException) as info:
        only.convert_stream(io.BytesIO(CSV), file_extension=".csv")
    (attempt,) = info.value.attempts
    assert attempt.converter is boom and attempt.exc_info[1] is boom.error
    assert "boom" in str(info.value)


def test_resource_limits_stop_dispatch_without_fallback():
    md = MarkItDown(enable_builtins=False)
    md.register_converter(Boom(ArchiveLimitExceeded("too big")))
    md.register_converter(Upper(), priority=PRIORITY_GENERIC_FILE_FORMAT)
    with pytest.raises(ArchiveLimitExceeded):
        md.convert_stream(io.BytesIO(CSV), file_extension=".csv")


def test_unsupported_format_is_distinct_from_failed_conversion():
    with pytest.raises(UnsupportedFormatException):
        MarkItDown().convert_stream(io.BytesIO(bytes(range(256)) * 4))


def test_convert_response_headers_and_precedence():
    class Response:
        def __init__(self, headers, url="https://example.com/dir/file.txt"):
            self.headers, self.url = headers, url

        def iter_content(self, chunk_size=1):
            yield CSV

    md = MarkItDown()
    seen = []

    class Spy(DocumentConverter):
        def accepts(self, file_stream, stream_info, **kwargs):
            seen.append(stream_info)
            return False

    md.register_converter(Spy())
    headers = {
        "content-type": "text/csv; charset=utf-8",
        "content-disposition": "attachment; filename=\"plain.txt\"; filename*=UTF-8''r%C3%A9sum%C3%A9.csv",
    }
    assert md.convert_response(Response(headers)).markdown == CSV_MARKDOWN
    first = seen[0]
    assert (first.filename, first.extension, first.charset) == ("résumé.csv", ".csv", "utf-8")
    assert first.url == "https://example.com/dir/file.txt"

    seen.clear()
    md.convert_response(
        Response(headers), stream_info=StreamInfo(extension=".csv"), url="https://mock/x"
    )
    assert (seen[0].url, seen[0].extension) == ("https://mock/x", ".csv")


def test_convert_url_sets_requests_connect_and_read_timeouts(monkeypatch):
    class Session:
        def __init__(self):
            self.headers = {}

        def get(self, url, *, stream, timeout=None):
            assert stream and timeout == (10, 60)
            raise TimeoutError

    monkeypatch.setitem(sys.modules, "requests", SimpleNamespace(Session=Session))
    with pytest.raises(TimeoutError):
        MarkItDown().convert("https://example.org/file.txt")


def test_convert_url_sets_urllib_socket_timeout(monkeypatch):
    def urlopen(request, *, timeout=None):
        assert timeout == 60
        raise TimeoutError

    monkeypatch.setitem(sys.modules, "requests", None)
    monkeypatch.setattr("urllib.request.urlopen", urlopen)
    with pytest.raises(TimeoutError):
        MarkItDown().convert("http://example.org/file.txt")


def test_convert_url_and_uri_use_session_and_mock_url():
    class Session:
        headers = {}

        def get(self, url, stream=True):
            session = self

            class Response:
                headers = {"content-type": "text/csv"}
                url = "https://example.com/data"
                closed = False

                def raise_for_status(self):
                    pass

                def iter_content(self, chunk_size=1):
                    yield CSV

                def close(self):
                    Response.closed = True

            session.response = Response
            return Response()

    session = Session()
    md = MarkItDown(requests_session=session)
    assert md.convert_url("https://example.com/data").markdown == CSV_MARKDOWN
    assert md.convert("HTTPS://example.com/data", url="https://mock/y").markdown == CSV_MARKDOWN
    assert session.response.closed


def test_bytearray_inputs_are_snapshotted_and_bytes_are_borrowed():
    session = markitfast._markitfast.Session()
    info = (None, ".csv", None, None, None, None)
    buffer = bytearray(CSV)
    assert session.convert(buffer, info)[0] == CSV_MARKDOWN
    assert session.convert(memoryview(CSV), info)[0] == CSV_MARKDOWN
    assert session.convert(CSV, info)[0] == CSV_MARKDOWN


def test_conversions_run_concurrently_with_independent_budgets():
    big = b"a,b\n" + b"1,2\n" * 200_000
    results, errors = [], []

    def work():
        try:
            results.append(MarkItDown().convert_stream(io.BytesIO(big), file_extension=".csv"))
        except Exception as error:  # pragma: no cover - reported below
            errors.append(error)

    threads = [threading.Thread(target=work) for _ in range(4)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert not errors and len(results) == 4
    assert len({r.markdown for r in results}) == 1


def test_fast_and_python_dispatch_agree_on_fixtures():
    fast = MarkItDown()
    slow = MarkItDown()
    slow.register_converter(Upper())  # not pristine: every conversion takes the Python loop
    assert fast._native_dispatch_ok({}) and not slow._native_dispatch_ok({})
    compared = 0
    for path in sorted(FIXTURES.glob("*/*")):
        if path.suffix not in {".csv", ".txt", ".json", ".html", ".docx", ".xlsx", ".pptx", ".ipynb", ".xml"}:
            continue
        try:
            expected = fast.convert(path).markdown
        except MarkItDownException:
            continue
        assert slow.convert(path).markdown == expected, path
        compared += 1
    assert compared > 5


def test_archive_limits_apply_to_zip_conversion():
    import zipfile

    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("a.txt", "x" * 100_000)
    md = MarkItDown(archive_limits=ArchiveLimits(max_member_bytes=1000))
    with pytest.raises(ArchiveLimitExceeded):
        md.convert_stream(io.BytesIO(buffer.getvalue()), file_extension=".zip")
    # A per-call override beats the instance limits.
    result = md.convert_stream(
        io.BytesIO(buffer.getvalue()), file_extension=".zip", archive_limits=ArchiveLimits()
    )
    assert "## File: a.txt" in result.markdown


def _install_plugin(tmp_path, monkeypatch, body):
    package = tmp_path / "fakeplugin.py"
    package.write_text(body)
    dist = tmp_path / "fakeplugin-1.0.dist-info"
    dist.mkdir()
    (dist / "METADATA").write_text("Metadata-Version: 2.1\nName: fakeplugin\nVersion: 1.0\n")
    (dist / "entry_points.txt").write_text("[markitdown.plugin]\nfake = fakeplugin\n")
    monkeypatch.syspath_prepend(str(tmp_path))
    monkeypatch.setattr(_markitdown, "_plugins", None)
    monkeypatch.delitem(sys.modules, "fakeplugin", raising=False)


def test_plugins_are_discovered_via_entry_point_and_loaded_once(tmp_path, monkeypatch):
    _install_plugin(
        tmp_path,
        monkeypatch,
        "from markitfast import DocumentConverter, DocumentConverterResult\n"
        "calls = []\n"
        "class Shout(DocumentConverter):\n"
        "    def accepts(self, s, i, **k): return i.extension == '.shout'\n"
        "    def convert(self, s, i, **k): return DocumentConverterResult(s.read().decode().upper() + '!')\n"
        "def register_converters(markitdown, **kwargs):\n"
        "    calls.append(kwargs)\n"
        "    markitdown.register_converter(Shout(), priority=-1)\n",
    )
    plain = MarkItDown()
    assert plain.convert_stream(io.BytesIO(b"hi"), file_extension=".shout").markdown == "hi"

    md = MarkItDown(enable_plugins=True, flavor="x")
    assert md.convert_stream(io.BytesIO(b"hi"), file_extension=".shout").markdown == "HI!"
    again = MarkItDown(enable_plugins=True)
    assert again.convert_stream(io.BytesIO(b"yo"), file_extension=".shout").markdown == "YO!"
    import fakeplugin

    assert len(fakeplugin.calls) == 2  # loaded once, registered per instance
    with pytest.warns(RuntimeWarning, match="already enabled"):
        md.enable_plugins()


def test_failing_plugin_warns_and_is_skipped(tmp_path, monkeypatch):
    _install_plugin(tmp_path, monkeypatch, "raise RuntimeError('cannot load')\n")
    with pytest.warns(UserWarning, match="failed to load"):
        md = MarkItDown(enable_plugins=True)
    assert md.convert_stream(io.BytesIO(CSV), file_extension=".csv").markdown == CSV_MARKDOWN


def test_plugin_registration_failure_warns(tmp_path, monkeypatch):
    _install_plugin(
        tmp_path,
        monkeypatch,
        "def register_converters(markitdown, **kwargs):\n    raise ValueError('nope')\n",
    )
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        MarkItDown(enable_plugins=True)
    assert any("failed to register" in str(w.message) for w in caught)


def test_nonseekable_stream_is_bounded(monkeypatch):
    import io

    from markitfast import MarkItDown, ResourceLimitExceeded, _native

    monkeypatch.setattr(_native, "MAX_INPUT_BYTES", 200_000)

    class Endless(io.RawIOBase):
        def readable(self):
            return True

        def seekable(self):
            return False

        def readinto(self, b):
            b[:] = b"a" * len(b)
            return len(b)

    import pytest

    with pytest.raises(ResourceLimitExceeded):
        MarkItDown().convert_stream(Endless())


def test_japanese_csv_and_explicit_metadata():
    data = "名前,都市,年齢\n佐藤,東京,30\n髙橋,大阪,29\n".encode("cp932")
    md = MarkItDown()
    assert "| 髙橋 | 大阪 | 29 |" in md.convert_stream(io.BytesIO(data)).markdown
    hint = StreamInfo(extension=".json", mimetype="text/plain", charset="utf-8")
    assert md._get_stream_info_guesses(io.BytesIO(b"{}"), hint)[0] == hint


def test_converter_interfaces_without_optional_dependencies():
    from markitfast.converters import HtmlConverter, YouTubeConverter

    assert HtmlConverter().convert_string("<p>One <strong>two</strong></p>").markdown == "One **two**"
    youtube = YouTubeConverter()
    assert youtube._get_video_id("https://youtu.be/abc?time=10") == "abc"
    assert youtube._get_video_id("https://example.org/watch?v=abc") is None


def test_pdf_backend_selection_and_limits():
    pdf = FIXTURES / "pdf" / "sample_prose.pdf"
    rust = MarkItDown(pdf_backend="rust")
    assert rust.convert(pdf).markdown
    with pytest.raises(ValueError, match="pdf_backend"):
        MarkItDown(pdf_backend="unsupported")
    from importlib.util import find_spec

    if find_spec("pdfplumber") is None:
        with pytest.raises(markitfast.MissingDependencyException):
            MarkItDown(pdf_backend="python")
        assert MarkItDown().convert(pdf).markdown == rust.convert(pdf).markdown
    else:
        python = MarkItDown(pdf_backend="python")
        expected = python.convert(pdf).markdown
        assert MarkItDown().convert_stream(io.BytesIO(pdf.read_bytes())).markdown == expected
    with pytest.raises(ResourceLimitExceeded):
        MarkItDown(pdf_backend="rust", pdf_limits=PdfLimits(max_input_bytes=100)).convert(pdf)


def test_deep_html_warning_does_not_leak_between_conversions():
    md = MarkItDown()
    deep = b"<div>" * 500 + b"content" + b"</div>" * 500
    with pytest.warns(UserWarning, match="deeply nested"):
        assert md.convert_stream(io.BytesIO(deep), file_extension=".html").markdown == "content"
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        result = md.convert_stream(io.BytesIO(b"<p>Hello</p>"), file_extension=".html")
        assert result.markdown == "Hello"
