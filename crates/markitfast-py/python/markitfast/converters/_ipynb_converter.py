"""IpynbConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['IpynbConverter']


class IpynbConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "IpynbConverter"
