"""Regression checks for budgets crossing Python and Rust converters."""

from io import BytesIO
from pathlib import Path
from zipfile import ZipFile

import pytest

from markitfast import (
    ArchiveLimitExceeded,
    ArchiveLimits,
    DocumentConverter,
    MarkItDown,
    ResourceLimitExceeded,
    _markitfast,
    _native,
)


def pack(*members):
    data = BytesIO()
    with ZipFile(data, "w") as archive:
        for name, contents in members:
            archive.writestr(name, contents)
    return data.getvalue()


@pytest.mark.parametrize("custom_registry", [False, True])
def test_office_archives_use_parent_zip_budget(custom_registry):
    md = MarkItDown()
    if custom_registry:
        class Decline(DocumentConverter):
            def accepts(self, *args, **kwargs):
                return False

            def convert(self, *args, **kwargs):
                raise AssertionError("declined converter called")

        md.register_converter(Decline())

    path = Path(__file__).resolve().parents[3] / "tests/fixtures/docx/sample.docx"
    doc = path.read_bytes()
    with ZipFile(BytesIO(doc)) as archive:
        entries = len(archive.infolist())
    bundle = pack(("one.docx", doc), ("two.docx", doc))

    def convert(**limits):
        return md.convert_stream(
            BytesIO(bundle), file_extension=".zip", archive_limits=ArchiveLimits(**limits)
        ).markdown

    with pytest.raises(ArchiveLimitExceeded):
        convert(max_depth=1)
    with pytest.raises(ArchiveLimitExceeded):
        convert(max_entries=2 + entries)
    # Enough for both outer members plus one native read, but not both.
    session = _markitfast.Session()
    session.convert(doc, (None, ".docx", None, None, None, None))
    consumed, _ = session.archive_usage()
    assert consumed > 0
    exact = 2 * (len(doc) + consumed)
    with pytest.raises(ArchiveLimitExceeded):
        convert(max_total_bytes=exact - 1)
    assert convert(max_depth=2, max_total_bytes=exact).count("Architecture Specification") == 2


def test_exhausted_zip_can_still_render_plain_member():
    result = MarkItDown().convert_stream(
        BytesIO(pack(("note.txt", b"hello"))),
        file_extension=".zip",
        archive_limits=ArchiveLimits(max_entries=1, max_depth=1, max_total_bytes=5),
    )
    assert "hello" in result.markdown


def test_enclosing_session_preserves_archive_error():
    bundle = pack(("nested.zip", pack(("note.txt", b"hello"))))
    with pytest.raises(ArchiveLimitExceeded, match="entry count"):
        MarkItDown(archive_limits=ArchiveLimits(max_entries=1)).convert_stream(
            BytesIO(bundle), file_extension=".zip"
        )


def test_http_and_data_uris_apply_general_limit_before_buffering(monkeypatch):
    monkeypatch.setattr(_native, "MAX_INPUT_BYTES", 5)
    md = MarkItDown()

    class Response:
        headers = {"content-type": "text/plain"}
        url = "https://example.org/note.txt"

        def iter_content(self, chunk_size):
            yield b"hello"
            yield b"!"
            raise AssertionError("read past input limit")

    with pytest.raises(ResourceLimitExceeded):
        md.convert_response(Response())
    with pytest.raises(ResourceLimitExceeded):
        md.convert_uri("data:text/plain,hello!")
    assert md.convert_uri("data:text/plain,hello").markdown == "hello"


def test_timeout_overflow_is_a_python_error():
    with pytest.raises(ValueError, match="timeout"):
        _markitfast.Session(timeout=1e30)


def test_read_only_stream_without_seekable():
    class Reader:
        read = BytesIO(b"hello").read

    assert MarkItDown().convert(Reader(), file_extension=".txt").markdown == "hello"


def test_ragged_csv_padding_is_a_terminal_resource_limit(tmp_path):
    path = tmp_path / "ragged.csv"
    path.write_bytes(b"," * 4096 + b"\n" + b'"x,y"\n' * 4096)
    with pytest.raises(ResourceLimitExceeded, match="CSV table"):
        MarkItDown().convert(path)
