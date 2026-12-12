"""markitfast: a fast Rust drop-in replacement for MarkItDown.

Usage matches MarkItDown:

    from markitfast import MarkItDown
    result = MarkItDown().convert("report.csv")
    print(result.markdown)
"""

import os
from typing import BinaryIO, Optional, Union

from ._markitfast import DocumentConverterResult, convert_bytes, convert_local

__all__ = ["MarkItDown", "DocumentConverterResult"]


class MarkItDown:
    """Same interface as markitdown.MarkItDown (work in progress)."""

    def __init__(self, enable_plugins: bool = False, **kwargs) -> None:
        self.enable_plugins = enable_plugins

    def convert(
        self, source: Union[str, os.PathLike, BinaryIO], **kwargs
    ) -> DocumentConverterResult:
        if hasattr(source, "read"):
            return self.convert_stream(source, **kwargs)
        return self.convert_local(source, **kwargs)

    def convert_local(
        self, path: Union[str, os.PathLike], **kwargs
    ) -> DocumentConverterResult:
        return convert_local(os.fspath(path))

    def convert_stream(
        self, stream: BinaryIO, file_extension: Optional[str] = None, **kwargs
    ) -> DocumentConverterResult:
        return convert_bytes(stream.read(), file_extension)
