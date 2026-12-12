"""BingSerpConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['BingSerpConverter']


class BingSerpConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "BingSerpConverter"
