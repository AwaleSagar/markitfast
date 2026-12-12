"""DocxConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['DocxConverter']


class DocxConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "DocxConverter"
