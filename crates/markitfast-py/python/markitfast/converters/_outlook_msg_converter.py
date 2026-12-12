"""OutlookMsgConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

__all__ = ['OutlookMsgConverter']


class OutlookMsgConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "OutlookMsgConverter"
