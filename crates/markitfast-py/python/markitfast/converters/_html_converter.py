"""HtmlConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['HtmlConverter']


class HtmlConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "HtmlConverter"
