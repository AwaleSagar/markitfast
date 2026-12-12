"""EpubConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['EpubConverter']


class EpubConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "EpubConverter"
