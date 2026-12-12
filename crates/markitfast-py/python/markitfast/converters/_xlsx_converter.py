# The sheet-view repair helpers are adapted from Microsoft MarkItDown v0.1.10
# (https://github.com/microsoft/markitdown), MIT License, Copyright (c) Microsoft Corporation.
"""XlsxConverter and XlsConverter: implemented in Rust (markitfast-core)."""

import io
import re
import zipfile
from typing import BinaryIO

from .._archive import open_archive
from ._native_converter import NativeConverter

__all__ = ["XlsxConverter", "XlsConverter"]

# Some producers write the legacy attribute "showZeroes" on <sheetView>, where the
# schema calls it "showZeros". openpyxl rejects the unknown attribute outright, so the
# workbook is repaired by renaming it. The rename is confined to <sheetView> start tags.
_SHEET_VIEW_START_TAG = re.compile(rb"<sheetView(?=[\s/>])[^>]*>")
_SHOW_ZEROES_ATTRIBUTE = re.compile(rb"(?<=[\s])showZeroes(\s*=)")


def _rename_show_zeroes_attribute(data: bytes) -> bytes:
    return _SHEET_VIEW_START_TAG.sub(
        lambda match: _SHOW_ZEROES_ATTRIBUTE.sub(rb"showZeros\1", match.group(0)),
        data,
    )


def _repair_sheetview_show_zeroes(
    file_stream: BinaryIO, start_pos: int = 0
) -> io.BytesIO:
    file_stream.seek(start_pos)
    repaired_stream = io.BytesIO()

    with open_archive(file_stream) as source:
        with zipfile.ZipFile(repaired_stream, "w", zipfile.ZIP_DEFLATED) as target:
            for item in source.infolist():
                data = source.read_bytes(item)
                if (
                    item.filename.startswith("xl/worksheets/")
                    and item.filename.endswith(".xml")
                    and b"showZeroes" in data
                ):
                    data = _rename_show_zeroes_attribute(data)
                target.writestr(item, data)

    repaired_stream.seek(0)
    return repaired_stream


class XlsxConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "XlsxConverter"


class XlsConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "XlsConverter"
