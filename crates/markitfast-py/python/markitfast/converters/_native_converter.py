"""Base class for converters implemented by the Rust extension."""

from typing import Any, BinaryIO

from .. import _native
from .._base_converter import DocumentConverter, DocumentConverterResult
from .._stream_info import StreamInfo

_OPTION_KEYS = ("keep_data_uris", "style_map", "llm_prompt", "strict")


def native_options(kwargs: dict) -> dict:
    """Options the Rust session understands, from converter keyword arguments."""
    options = {key: kwargs[key] for key in _OPTION_KEYS if key in kwargs}
    if "archive_limits" in kwargs:
        options["archive_limits"] = kwargs["archive_limits"]
    if "pdf_limits" in kwargs:
        options["pdf_limits"] = kwargs["pdf_limits"]
    return options


class NativeConverter(DocumentConverter):
    """A ``DocumentConverter`` whose work is done by a named Rust converter."""

    NATIVE_NAME = ""

    def accepts(
        self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any
    ) -> bool:
        return _native.accepts(
            self.NATIVE_NAME, file_stream, stream_info, **native_options(kwargs)
        )

    def convert(
        self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any
    ) -> DocumentConverterResult:
        markdown, title = _native.convert(
            self.NATIVE_NAME, file_stream, stream_info, **native_options(kwargs)
        )
        return DocumentConverterResult(markdown=markdown, title=title)
