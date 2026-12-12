# The two helpers below are adapted from Microsoft MarkItDown v0.1.10
# (https://github.com/microsoft/markitdown), MIT License, Copyright (c) Microsoft Corporation.
"""PdfConverter: implemented in Rust (markitfast-core)."""

import re
from contextlib import nullcontext
from typing import Any, BinaryIO

from .. import _native
from .._base_converter import DocumentConverterResult
from .._exceptions import UnsupportedFormatException
from .._pdf_limits import has_zip_header, pdf_budget, pdf_context
from .._stream_info import StreamInfo
from ._native_converter import NativeConverter

__all__ = ["PdfConverter", "PARTIAL_NUMBERING_PATTERN"]

# Pattern for MasterFormat-style partial numbering (e.g., ".1", ".2", ".10")
PARTIAL_NUMBERING_PATTERN = re.compile(r"^\.\d+$")


def _merge_partial_numbering_lines(text: str) -> str:
    """
    Post-process extracted text to merge MasterFormat-style partial numbering
    with the following text line.

    MasterFormat documents use partial numbering like:
        .1  The intent of this Request for Proposal...
        .2  Available information relative to...

    Some PDF extractors split these into separate lines:
        .1
        The intent of this Request for Proposal...

    This function merges them back together.
    """
    lines = text.split("\n")
    result_lines: list[str] = []
    i = 0

    while i < len(lines):
        line = lines[i]
        stripped = line.strip()

        # Check if this line is ONLY a partial numbering
        if PARTIAL_NUMBERING_PATTERN.match(stripped):
            # Look for the next non-empty line to merge with
            j = i + 1
            while j < len(lines) and not lines[j].strip():
                j += 1

            if j < len(lines):
                # Merge the partial numbering with the next line
                next_line = lines[j].strip()
                result_lines.append(f"{stripped} {next_line}")
                i = j + 1  # Skip past the merged line
            else:
                # No next line to merge with, keep as is
                result_lines.append(line)
                i += 1
        else:
            result_lines.append(line)
            i += 1

    return "\n".join(result_lines)


class PdfConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "PdfConverter"

    def convert(
        self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any
    ) -> DocumentConverterResult:
        # An enclosing ZIP takes precedence over PDF hints.
        if has_zip_header(file_stream):
            raise UnsupportedFormatException("ZIP input is not a PDF")
        limits = kwargs.get("pdf_limits")
        scope = pdf_context(limits) if limits is not None else nullcontext(pdf_budget())
        with scope as budget:
            # Check the size before the Rust parser sees any of the input.
            budget.input_size(len(_native.read_remaining(file_stream)))
            return super().convert(file_stream, stream_info, **kwargs)
