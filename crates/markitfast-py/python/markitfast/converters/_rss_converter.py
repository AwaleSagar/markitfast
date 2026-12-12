"""RssConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['RssConverter']


class RssConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "RssConverter"
