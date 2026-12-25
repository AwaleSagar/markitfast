"""Glue between the Rust extension and the Python converter protocol.

The extension converts ``bytes``. Converters receive binary streams, so this
module reads them in bounded chunks, shares one Rust ``Session`` (and with it
the resource budgets) across every attempt of a top-level conversion, and maps
native errors onto MarkItDown's exception hierarchy.
"""

from __future__ import annotations

import io
import threading
from contextlib import contextmanager
from contextvars import ContextVar
from typing import Any, BinaryIO, Iterator, Optional, Tuple

from . import _archive, _pdf_limits
from . import _markitfast as native
from ._archive import ArchiveLimits
from ._exceptions import (
    ArchiveLimitExceeded,
    MissingDependencyException,
    ResourceLimitExceeded,
    UnsupportedFormatException,
)
from ._pdf_limits import PdfLimits
from ._stream_info import StreamInfo

CHUNK_SIZE = 64 * 1024
#: Largest input read into memory (matches the Rust ``max_input_bytes`` default).
MAX_INPUT_BYTES = 512 * 1024 * 1024

NativeError = native.NativeError
HAS_BUILTIN_OCR: bool = bool(getattr(native, "HAS_BUILTIN_OCR", False))

_current_session: ContextVar[Optional["native.Session"]] = ContextVar(
    "markitfast_session", default=None
)
_local = threading.local()


def info_tuple(info: StreamInfo) -> Tuple[Optional[str], ...]:
    """The tuple form of a ``StreamInfo``, in the extension's field order."""
    return (
        info.mimetype,
        info.extension,
        info.charset,
        info.filename,
        info.local_path,
        info.url,
    )


def info_from_tuple(t: Tuple[Optional[str], ...]) -> StreamInfo:
    return StreamInfo(
        mimetype=t[0],
        extension=t[1],
        charset=t[2],
        filename=t[3],
        local_path=t[4],
        url=t[5],
    )


def archive_tuple(limits: ArchiveLimits) -> Tuple[Any, ...]:
    return (
        limits.max_member_bytes,
        limits.max_total_bytes,
        limits.max_entries,
        limits.max_depth,
        float(limits.max_compression_ratio),
        limits.ratio_grace_bytes,
    )


def pdf_tuple(limits: PdfLimits) -> Tuple[int, ...]:
    return (
        limits.max_input_bytes,
        limits.max_chars_per_page,
        limits.max_total_chars,
        limits.max_output_chars,
    )


def translate(error: "native.NativeError") -> Exception:
    """Map a native error onto MarkItDown's exception types."""
    kind, message = (list(error.args) + ["", ""])[:2]
    if kind == "archive_limit":
        return ArchiveLimitExceeded(message)
    if kind == "resource_limit":
        return ResourceLimitExceeded(message)
    if kind == "missing_dependency":
        return MissingDependencyException(message)
    if kind == "unsupported":
        return UnsupportedFormatException(message)
    if kind == "io":
        return OSError(message)
    return ValueError(message)


def new_session(
    archive_limits: Optional[ArchiveLimits] = None,
    pdf_limits: Optional[PdfLimits] = None,
    **options: Any,
) -> "native.Session":
    """Create a Rust session. Unset limits follow the active Python budgets."""
    budget = _archive._current_budget.get()
    used = None
    if budget is not None:
        budget.check()
        archive_limits = budget.limits
        used = (budget.bytes_read, budget.entries, budget.depth)
    elif archive_limits is None:
        archive_limits = ArchiveLimits()
    if pdf_limits is None:
        pdf_budget = _pdf_limits._current_pdf_budget.get()
        pdf_limits = pdf_budget.limits if pdf_budget is not None else PdfLimits()
    style_map = options.get("style_map")
    llm_prompt = options.get("llm_prompt")
    ocr_language = options.get("ocr_language")
    return native.Session(
        archive=archive_tuple(archive_limits),
        archive_used=used,
        pdf=pdf_tuple(pdf_limits),
        keep_data_uris=bool(options.get("keep_data_uris", False)),
        style_map=style_map if isinstance(style_map, str) else None,
        llm_prompt=llm_prompt if isinstance(llm_prompt, str) else None,
        strict=bool(options.get("strict", False)),
        native_pdf=options.get("native_pdf", True),
        warn_on_scanned_pages=bool(options.get("warn_on_scanned_pages", False)),
        ocr=options.get("ocr"),
        language=ocr_language if isinstance(ocr_language, str) else None,
    )


@contextmanager
def conversion_session(**options: Any) -> Iterator["native.Session"]:
    """Charge native reads, including failed attempts, before the next sibling."""
    session = new_session(**options)
    budget = _archive._current_budget.get()
    try:
        yield session
    except NativeError as error:
        if budget is not None and error.args[:1] == ("archive_limit",):
            budget.fail(str(translate(error)))
        raise
    finally:
        if budget is not None:
            size, entries = session.archive_usage()
            budget.bytes_read += size
            budget.entries += entries
            # Preserve a terminal failure already raised by a Python converter.
            if budget.failure is None:
                if budget.remaining < 0:
                    budget.fail("Archive total expansion limit exceeded")
                if budget.entries > budget.limits.max_entries:
                    budget.fail("Archive entry count limit exceeded")


@contextmanager
def session_scope(session: "native.Session") -> Iterator["native.Session"]:
    """Install ``session`` for the converters run inside the block."""
    token = _current_session.set(session)
    _local.cache = None
    try:
        yield session
    finally:
        _current_session.reset(token)
        _local.cache = None


def current_session(**options: Any) -> "native.Session":
    session = _current_session.get()
    return session if session is not None else new_session(**options)


def in_session() -> bool:
    return _current_session.get() is not None


def read_remaining(stream: BinaryIO, limit: int = MAX_INPUT_BYTES) -> bytes:
    """Read the rest of ``stream`` in bounded chunks, restoring its position.

    Inside a ``session_scope`` the bytes are cached by stream identity and
    position, so each converter's ``accepts`` does not re-read the input.
    """
    cache = getattr(_local, "cache", None) if in_session() else None
    try:
        position = stream.tell()
    except (OSError, ValueError):
        position = None
    if cache is not None and position is not None:
        key, data = cache
        if key == (id(stream), position):
            return data
    data = _read_all(stream, limit)
    if position is not None:
        stream.seek(position)
        if in_session():
            _local.cache = ((id(stream), position), data)
    return data


def _read_all(stream: BinaryIO, limit: int) -> bytes:
    if type(stream) is io.BytesIO:
        position = stream.tell()
        view = stream.getvalue() if position == 0 else None
        if view is not None:
            if len(view) > limit:
                raise ResourceLimitExceeded(f"input is larger than the {limit}-byte limit")
            return view
    chunks = []
    total = 0
    while True:
        chunk = stream.read(min(CHUNK_SIZE, limit - total + 1))
        if not chunk:
            break
        total += len(chunk)
        if total > limit:
            raise ResourceLimitExceeded(f"input is larger than the {limit}-byte limit")
        chunks.append(bytes(chunk))
    return chunks[0] if len(chunks) == 1 else b"".join(chunks)


def accepts(name: str, stream: BinaryIO, info: StreamInfo, **options: Any) -> bool:
    data = read_remaining(stream)
    try:
        return current_session(**options).accepts(name, data, info_tuple(info))
    except NativeError as error:
        raise translate(error) from None


def convert(name: str, stream: BinaryIO, info: StreamInfo, **options: Any):
    """Run one native converter, returning ``(markdown, title, warnings)``."""
    data = read_remaining(stream)
    try:
        return current_session(**options).convert_one(name, data, info_tuple(info))
    except NativeError as error:
        raise translate(error) from None


def guess_stream_info(data: bytes, base_guess: StreamInfo) -> list:
    """Ordered ``StreamInfo`` guesses for ``data``, detected in Rust."""
    guesses = []
    for raw in native.guess_stream_info(data, info_tuple(base_guess)):
        info = info_from_tuple(raw)
        updates = {}
        if base_guess.mimetype is None:
            if info.extension == ".ipynb":
                updates["mimetype"] = "application/json"
            elif info.extension == ".xml":
                updates["mimetype"] = "text/xml"
        if base_guess.charset is None and info.charset == "utf-8" and data.isascii():
            updates["charset"] = "ascii"
        guesses.append(info.copy_and_update(**updates) if updates else info)
    return guesses
