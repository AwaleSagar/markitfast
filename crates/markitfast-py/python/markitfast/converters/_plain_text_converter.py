"""PlainTextConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['PlainTextConverter']


class PlainTextConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "PlainTextConverter"
