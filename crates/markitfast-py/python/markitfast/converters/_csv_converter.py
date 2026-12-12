"""CsvConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['CsvConverter']


class CsvConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "CsvConverter"
