# Adapted from Microsoft MarkItDown v0.1.10 (https://github.com/microsoft/markitdown),
# MIT License, Copyright (c) Microsoft Corporation. See MICROSOFT-LICENSE.txt.
"""EpubConverter: implemented in Rust (markitfast-core)."""

from typing import Any, List
from xml.dom.minidom import Document

from ._native_converter import NativeConverter

__all__ = ["EpubConverter"]


class EpubConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "EpubConverter"

    def _get_text_from_node(self, dom: Document, tag_name: str) -> str | None:
        """Convenience function to extract a single occurrence of a tag (e.g., title)."""
        texts = self._get_all_texts_from_nodes(dom, tag_name)
        if len(texts) > 0:
            return texts[0]
        else:
            return None

    def _get_all_texts_from_nodes(self, dom: Document, tag_name: str) -> List[str]:
        """Helper function to extract all occurrences of a tag (e.g., multiple authors)."""
        texts: List[str] = []
        for node in dom.getElementsByTagName(tag_name):
            text_parts: List[str] = []
            self._collect_node_text(node, text_parts)
            text_val = "".join(text_parts).strip()
            if text_val:
                texts.append(text_val)
        return texts

    def _collect_node_text(self, node: Any, text_parts: List[str]) -> None:
        """Recursively collect text node values from a DOM node."""
        for child in node.childNodes:
            if child.nodeType in (child.TEXT_NODE, child.CDATA_SECTION_NODE):
                if child.nodeValue:
                    text_parts.append(child.nodeValue)
            elif child.hasChildNodes():
                self._collect_node_text(child, text_parts)
