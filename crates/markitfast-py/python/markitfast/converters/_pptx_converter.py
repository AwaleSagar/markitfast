"""PptxConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['PptxConverter']


class PptxConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "PptxConverter"
