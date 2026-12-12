"""WikipediaConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['WikipediaConverter']


class WikipediaConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "WikipediaConverter"
