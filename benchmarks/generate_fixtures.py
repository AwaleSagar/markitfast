#!/usr/bin/env python3
"""Deterministic generator for redistributable markitfast test fixtures.

Produces small, realistic, MIT-licensed fixtures under ``tests/fixtures/`` for
every format supported by Microsoft MarkItDown v0.1.10 and markitfast, covering
normal, empty, malformed, and security/limit edge cases.

All generated files are original synthetic works created solely by this script
(MIT License, markitfast contributors) with fixed timestamps and deterministic
PRNG seeds so re-running the script yields byte-identical output.

Usage:
    /tmp/markitfast-ref-venv/bin/python benchmarks/generate_fixtures.py
"""

from __future__ import annotations

import base64
import io
import json
import math
import os
import re
import struct
import wave
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

from PIL import Image, ImageDraw, PngImagePlugin, TiffImagePlugin
import openpyxl
from pptx import Presentation
from pptx.chart.data import CategoryChartData
from pptx.enum.chart import XL_CHART_TYPE
from pptx.util import Inches

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURES_DIR = REPO_ROOT / "tests" / "fixtures"
BENCHMARKS_DIR = REPO_ROOT / "benchmarks"
FIXED_ZIP_TIME = (2025, 1, 1, 0, 0, 0)
FIXED_DT = datetime(2025, 1, 1, 0, 0, 0, tzinfo=timezone.utc)
FIXED_DT_NAIVE = datetime(2025, 1, 1, 0, 0, 0)


# ---------------------------------------------------------------------------
# Deterministic archive helpers
# ---------------------------------------------------------------------------


def write_bytes(rel_path: str, data: bytes) -> Path:
    path = FIXTURES_DIR / rel_path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def write_text(rel_path: str, text: str, encoding: str = "utf-8") -> Path:
    return write_bytes(rel_path, text.encode(encoding))


def make_deterministic_zip(
    entries: List[Tuple[str, bytes, int]],
) -> bytes:
    """Build a byte-deterministic ZIP archive with fixed timestamps."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        for name, data, compress_type in entries:
            zi = zipfile.ZipInfo(filename=name, date_time=FIXED_ZIP_TIME)
            zi.compress_type = compress_type
            zi.create_system = 3
            zi.external_attr = 0o644 << 16
            zf.writestr(zi, data, compress_type=compress_type)
    return buf.getvalue()


_CORE_DATE_RE = re.compile(
    rb"(<dcterms:(?:created|modified)\b[^>]*>)[^<]*(</dcterms:(?:created|modified)>)"
)


def normalize_zip_bytes(raw_zip: bytes) -> bytes:
    """Repack an existing ZIP archive deterministically with fixed timestamps."""
    src = io.BytesIO(raw_zip)
    entries: List[Tuple[str, bytes, int]] = []
    with zipfile.ZipFile(src, "r") as zin:
        for info in sorted(zin.infolist(), key=lambda i: i.filename):
            if info.is_dir():
                continue
            data = zin.read(info.filename)
            if info.filename == "docProps/core.xml":
                data = _CORE_DATE_RE.sub(rb"\g<1>2025-01-01T00:00:00Z\g<2>", data)
            elif info.filename.lower().endswith((".xlsx", ".zip")):
                data = normalize_zip_bytes(data)
            entries.append((info.filename, data, zipfile.ZIP_DEFLATED))
    return make_deterministic_zip(entries)


# ---------------------------------------------------------------------------
# Minimal MS-CFB (OLE2 v3) compound document writer (pure Python)
# ---------------------------------------------------------------------------


class CfbBuilder:
    """Build valid MS-CFB v3 (512-byte sector) compound files for XLS & MSG.

    Supports nested storages, mini-stream/mini-FAT for streams < 4096 bytes,
    regular FAT sectors for streams >= 4096 bytes, and MS-CFB-sorted BST
    directory links so olefile, xlrd, and Rust cfb/calamine all parse cleanly.
    """

    SECTOR_SIZE = 512
    MINI_SECTOR_SIZE = 64
    MINI_CUTOFF = 4096
    FREESECT = 0xFFFFFFFF
    ENDOFCHAIN = 0xFFFFFFFE
    FATSECT = 0xFFFFFFFD
    NOSTREAM = 0xFFFFFFFF

    def __init__(self) -> None:
        # Tree node: {"name": str, "type": int, "data": bytes, "children": dict}
        self._root: Dict[str, Any] = {
            "name": "Root Entry",
            "type": 5,
            "data": b"",
            "children": {},
        }

    def add_stream(self, path: Tuple[str, ...], data: bytes) -> None:
        node = self._root
        for part in path[:-1]:
            if part not in node["children"]:
                node["children"][part] = {
                    "name": part,
                    "type": 1,  # Storage
                    "data": b"",
                    "children": {},
                }
            node = node["children"][part]
        leaf = path[-1]
        node["children"][leaf] = {
            "name": leaf,
            "type": 2,  # Stream
            "data": data,
            "children": {},
        }

    def add_storage(self, path: Tuple[str, ...]) -> None:
        node = self._root
        for part in path:
            if part not in node["children"]:
                node["children"][part] = {
                    "name": part,
                    "type": 1,
                    "data": b"",
                    "children": {},
                }
            node = node["children"][part]

    @staticmethod
    def _cfb_name_key(name: str) -> Tuple[int, str]:
        return (len(name), name.upper())

    def build(self) -> bytes:
        # Flatten directory nodes and assign DIDs
        nodes: List[Dict[str, Any]] = []

        def collect(node: Dict[str, Any]) -> int:
            did = len(nodes)
            node["did"] = did
            node["left"] = self.NOSTREAM
            node["right"] = self.NOSTREAM
            node["child"] = self.NOSTREAM
            node["color"] = 1  # black
            node["start_sect"] = self.ENDOFCHAIN
            nodes.append(node)
            child_list = sorted(
                node["children"].values(),
                key=lambda n: self._cfb_name_key(n["name"]),
            )
            child_dids = [collect(c) for c in child_list]
            if child_dids:
                node["child"] = self._build_bst(nodes, child_dids)
                nodes[node["child"]]["color"] = 1
            return did

        collect(self._root)

        # Allocate mini-stream (streams < 4096 bytes) and regular sectors
        mini_fat: List[int] = []
        mini_stream = bytearray()
        fat: List[int] = []
        sectors: List[bytes] = []

        def alloc_regular_chain(raw: bytes) -> int:
            if not raw:
                return self.ENDOFCHAIN
            start = len(sectors)
            num = (len(raw) + self.SECTOR_SIZE - 1) // self.SECTOR_SIZE
            for i in range(num):
                chunk = raw[i * self.SECTOR_SIZE : (i + 1) * self.SECTOR_SIZE]
                if len(chunk) < self.SECTOR_SIZE:
                    chunk = chunk + b"\x00" * (self.SECTOR_SIZE - len(chunk))
                sectors.append(chunk)
                fat.append(start + i + 1 if i + 1 < num else self.ENDOFCHAIN)
            return start

        def alloc_mini_chain(raw: bytes) -> int:
            if not raw:
                return self.ENDOFCHAIN
            start = len(mini_fat)
            num = (len(raw) + self.MINI_SECTOR_SIZE - 1) // self.MINI_SECTOR_SIZE
            for i in range(num):
                chunk = raw[i * self.MINI_SECTOR_SIZE : (i + 1) * self.MINI_SECTOR_SIZE]
                if len(chunk) < self.MINI_SECTOR_SIZE:
                    chunk = chunk + b"\x00" * (self.MINI_SECTOR_SIZE - len(chunk))
                mini_stream.extend(chunk)
                mini_fat.append(start + i + 1 if i + 1 < num else self.ENDOFCHAIN)
            return start

        for node in nodes[1:]:
            if node["type"] == 2:
                raw = node["data"]
                if len(raw) == 0:
                    node["start_sect"] = self.ENDOFCHAIN
                elif len(raw) < self.MINI_CUTOFF:
                    node["start_sect"] = alloc_mini_chain(raw)
                else:
                    node["start_sect"] = alloc_regular_chain(raw)

        # Store mini-stream in regular sectors and attach to Root Entry
        if mini_stream:
            self._root["start_sect"] = alloc_regular_chain(bytes(mini_stream))
            self._root["data"] = bytes(mini_stream)
        else:
            self._root["start_sect"] = self.ENDOFCHAIN
            self._root["data"] = b""

        # Store mini-FAT in regular sectors
        first_minifat_sect = self.ENDOFCHAIN
        num_minifat_sects = 0
        if mini_fat:
            entries_per_sect = self.SECTOR_SIZE // 4
            padded_mf = list(mini_fat)
            rem = len(padded_mf) % entries_per_sect
            if rem:
                padded_mf.extend([self.FREESECT] * (entries_per_sect - rem))
            mf_bytes = b"".join(struct.pack("<I", v) for v in padded_mf)
            first_minifat_sect = alloc_regular_chain(mf_bytes)
            num_minifat_sects = len(mf_bytes) // self.SECTOR_SIZE

        # Build directory sectors
        dir_buf = bytearray()
        for node in nodes:
            dir_buf.extend(self._pack_dir_entry(node))
        while len(dir_buf) % self.SECTOR_SIZE != 0:
            dir_buf.extend(b"\x00" * 128)
        first_dir_sect = alloc_regular_chain(bytes(dir_buf))

        # Allocate FAT sectors iteratively until stable
        entries_per_fat = self.SECTOR_SIZE // 4
        num_fat_sects = max(1, (len(fat) + entries_per_fat - 1) // entries_per_fat)
        while len(fat) + num_fat_sects > num_fat_sects * entries_per_fat:
            num_fat_sects += 1

        fat_sector_ids: List[int] = []
        for _ in range(num_fat_sects):
            sid = len(fat)
            fat_sector_ids.append(sid)
            fat.append(self.FATSECT)

        while len(fat) < num_fat_sects * entries_per_fat:
            fat.append(self.FREESECT)

        for i in range(num_fat_sects):
            chunk = fat[i * entries_per_fat : (i + 1) * entries_per_fat]
            sectors.append(b"".join(struct.pack("<I", v) for v in chunk))

        # Build 512-byte CFB header
        difat = list(fat_sector_ids) + [self.FREESECT] * (109 - len(fat_sector_ids))
        header = bytearray()
        header.extend(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")  # Magic
        header.extend(b"\x00" * 16)  # CLSID
        header.extend(
            struct.pack(
                "<HHHHH6sIIIIIIIII",
                0x003E,  # Minor version
                0x0003,  # Major version 3
                0xFFFE,  # Little-endian
                9,  # Sector shift (512)
                6,  # Mini-sector shift (64)
                b"\x00" * 6,
                0,  # Directory sectors (0 for v3)
                num_fat_sects,
                first_dir_sect,
                0,  # Transaction signature
                self.MINI_CUTOFF,
                first_minifat_sect,
                num_minifat_sects,
                self.ENDOFCHAIN,  # First DIFAT sector
                0,  # Number of DIFAT sectors
            )
        )
        for d in difat:
            header.extend(struct.pack("<I", d))
        assert len(header) == self.SECTOR_SIZE
        return bytes(header) + b"".join(sectors)

    def _build_bst(self, nodes: List[Dict[str, Any]], dids: List[int]) -> int:
        if not dids:
            return self.NOSTREAM
        mid = len(dids) // 2
        root_did = dids[mid]
        nodes[root_did]["left"] = self._build_bst(nodes, dids[:mid])
        nodes[root_did]["right"] = self._build_bst(nodes, dids[mid + 1 :])
        return root_did

    def _pack_dir_entry(self, node: Dict[str, Any]) -> bytes:
        name_utf16 = (node["name"] + "\x00").encode("utf-16-le")
        assert len(name_utf16) <= 64
        padded_name = name_utf16 + b"\x00" * (64 - len(name_utf16))
        size = len(node["data"]) if node["type"] in (2, 5) else 0
        start = node["start_sect"] if node["type"] in (2, 5) else 0
        entry = struct.pack(
            "<64sHBBIII16sIQQIQ",
            padded_name,
            len(name_utf16),
            node["type"],
            node["color"],
            node["left"],
            node["right"],
            node["child"],
            b"\x00" * 16,  # CLSID
            0,  # State bits
            0,  # Creation time
            0,  # Modified time
            start,
            size,
        )
        assert len(entry) == 128
        return entry


# ---------------------------------------------------------------------------
# Minimal BIFF8 (.xls) writer
# ---------------------------------------------------------------------------


def _biff_record(rec_id: int, payload: bytes) -> bytes:
    return struct.pack("<HH", rec_id, len(payload)) + payload


def _biff8_unicode_short(text: str) -> bytes:
    raw = text.encode("utf-16-le")
    return struct.pack("<BB", len(text), 0x01) + raw


def _biff8_unicode_long(text: str) -> bytes:
    raw = text.encode("utf-16-le")
    return struct.pack("<HB", len(text), 0x01) + raw


def build_biff8_xls(sheets: List[Tuple[str, List[List[Any]]]]) -> bytes:
    """Build a valid multi-sheet BIFF8 .xls inside an MS-CFB container."""
    sst_strings: List[str] = []
    sst_index: Dict[str, int] = {}
    total_str_refs = 0

    def intern(s: str) -> int:
        nonlocal total_str_refs
        total_str_refs += 1
        if s not in sst_index:
            sst_index[s] = len(sst_strings)
            sst_strings.append(s)
        return sst_index[s]

    # Pre-build sheet substreams so we know SST entries
    sheet_blobs: List[bytes] = []
    for _name, rows in sheets:
        buf = bytearray()
        # BOF (Worksheet)
        buf.extend(_biff_record(0x0809, struct.pack("<HHHHII", 0x0600, 0x0010, 0x0DBB, 0x07CC, 0, 0x0600)))
        max_row = len(rows)
        max_col = max((len(r) for r in rows), default=0)
        buf.extend(_biff_record(0x0200, struct.pack("<IIHHH", 0, max_row, 0, max_col, 0)))
        for r_idx, row in enumerate(rows):
            for c_idx, val in enumerate(row):
                if val is None or val == "":
                    continue
                if isinstance(val, (int, float)):
                    buf.extend(_biff_record(0x0203, struct.pack("<HHHd", r_idx, c_idx, 0, float(val))))
                else:
                    idx = intern(str(val))
                    buf.extend(_biff_record(0x00FD, struct.pack("<HHHI", r_idx, c_idx, 0, idx)))
        buf.extend(_biff_record(0x000A, b""))
        sheet_blobs.append(bytes(buf))

    # Build Workbook Globals substream (two passes for BOUNDSHEET offsets)
    prefix = bytearray()
    prefix.extend(_biff_record(0x0809, struct.pack("<HHHHII", 0x0600, 0x0005, 0x0DBB, 0x07CC, 0, 0x0600)))
    prefix.extend(_biff_record(0x0042, struct.pack("<H", 1200)))  # CODEPAGE UTF-16LE
    prefix.extend(_biff_record(0x003D, struct.pack("<HHHHHHHHH", 0, 0, 10000, 6000, 0x0038, 0, 0, 1, 600)))
    # Minimal default XF record (index 0)
    prefix.extend(_biff_record(0x00E0, b"\x00" * 20))

    sst_payload = bytearray(struct.pack("<II", total_str_refs, len(sst_strings)))
    for s in sst_strings:
        sst_payload.extend(_biff8_unicode_long(s))
    suffix = _biff_record(0x00FC, bytes(sst_payload)) + _biff_record(0x000A, b"")

    bs_records_placeholder = b"".join(
        _biff_record(0x0085, struct.pack("<IBB", 0, 0, 0) + _biff8_unicode_short(name))
        for name, _ in sheets
    )
    globals_len = len(prefix) + len(bs_records_placeholder) + len(suffix)

    bs_records = bytearray()
    offset = globals_len
    for (name, _), blob in zip(sheets, sheet_blobs):
        bs_records.extend(
            _biff_record(0x0085, struct.pack("<IBB", offset, 0, 0) + _biff8_unicode_short(name))
        )
        offset += len(blob)

    workbook_stream = bytes(prefix) + bytes(bs_records) + suffix + b"".join(sheet_blobs)
    # Pad Workbook stream to >= 4096 bytes so it sits in regular sectors (standard for XLS)
    if len(workbook_stream) < 4096:
        workbook_stream += b"\x00" * (4096 - len(workbook_stream))

    cfb = CfbBuilder()
    cfb.add_stream(("Workbook",), workbook_stream)
    return cfb.build()


# ---------------------------------------------------------------------------
# Minimal Outlook MSG (.msg) writer
# ---------------------------------------------------------------------------


def build_outlook_msg(
    *,
    sender: str,
    to: str,
    subject: str,
    body: str,
    ansi_codepage: Optional[int] = None,
) -> bytes:
    """Build a valid Outlook .msg MS-CFB file (Unicode 001F or ANSI 001E)."""
    cfb = CfbBuilder()

    # __properties_version1.0: 32-byte top-level header + optional PT_LONG entries
    props = bytearray(32)
    if ansi_codepage is not None:
        # PR_MESSAGE_CODEPAGE (0x3FFD, PT_LONG=0x0003) & PR_INTERNET_CPID (0x3FDE)
        for prop_id in (0x3FFD, 0x3FDE):
            tag = (prop_id << 16) | 0x0003
            props.extend(struct.pack("<IIII", tag, 0x00000006, ansi_codepage, 0))
    cfb.add_stream(("__properties_version1.0",), bytes(props))

    # Recipient storage (used by OutlookMsgConverter content sniffing)
    cfb.add_storage(("__recip_version1.0_#00000000",))
    cfb.add_stream(
        ("__recip_version1.0_#00000000", "__properties_version1.0"),
        bytes(8),
    )

    def encode_val(text: str) -> Tuple[str, bytes]:
        if ansi_codepage is None:
            return "001F", text.encode("utf-16-le")
        codec = f"cp{ansi_codepage}"
        return "001E", text.encode(codec) + b"\x00"

    for tag_hex, val in (
        ("0C1F", sender),
        ("0E04", to),
        ("0037", subject),
        ("1000", body),
    ):
        if val:
            suffix, raw = encode_val(val)
            cfb.add_stream((f"__substg1.0_{tag_hex}{suffix}",), raw)

    return cfb.build()


# ---------------------------------------------------------------------------
# Minimal deterministic PDF 1.4 writer (pure Python)
# ---------------------------------------------------------------------------


def _pdf_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")


class PdfBuilder:
    """Minimal pure-Python PDF 1.4 builder with Helvetica/Courier + vector graphics."""

    def __init__(self) -> None:
        self._pages: List[Tuple[str, Dict[str, bytes]]] = []

    def add_page(
        self,
        stream_ops: str,
        xobjects: Optional[Dict[str, Tuple[int, int, bytes]]] = None,
    ) -> None:
        # xobjects maps name (e.g. "Im1") -> (width, height, raw_rgb_bytes)
        self._pages.append((stream_ops, xobjects or {}))  # type: ignore[arg-type]

    def build(self) -> bytes:
        objects: List[bytes] = []

        def add_obj(body: bytes) -> int:
            objects.append(body)
            return len(objects)

        # 1: Catalog (patched later), 2: Pages (patched later)
        catalog_id = add_obj(b"")
        pages_id = add_obj(b"")
        f_reg = add_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
        f_bold = add_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>")
        f_mono = add_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>")

        page_ids: List[int] = []
        for stream_ops, xobjs in self._pages:
            xobj_refs: List[str] = []
            for xname, (w, h, rgb) in xobjs.items():  # type: ignore[misc]
                img_hdr = (
                    f"<< /Type /XObject /Subtype /Image /Width {w} /Height {h} "
                    f"/ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {len(rgb)} >>\nstream\n"
                ).encode("ascii")
                img_id = add_obj(img_hdr + rgb + b"\nendstream")
                xobj_refs.append(f"/{xname} {img_id} 0 R")

            stream_bytes = stream_ops.encode("latin-1")
            content_id = add_obj(
                f"<< /Length {len(stream_bytes)} >>\nstream\n".encode("ascii")
                + stream_bytes
                + b"\nendstream"
            )
            xobj_dict = f" /XObject << {' '.join(xobj_refs)} >>" if xobj_refs else ""
            page_dict = (
                f"<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] "
                f"/Resources << /Font << /F1 {f_reg} 0 R /F2 {f_bold} 0 R /F3 {f_mono} 0 R >>{xobj_dict} >> "
                f"/Contents {content_id} 0 R >>"
            ).encode("ascii")
            page_ids.append(add_obj(page_dict))

        kids = " ".join(f"{pid} 0 R" for pid in page_ids)
        objects[pages_id - 1] = f"<< /Type /Pages /Kids [{kids}] /Count {len(page_ids)} >>".encode("ascii")
        objects[catalog_id - 1] = f"<< /Type /Catalog /Pages {pages_id} 0 R >>".encode("ascii")

        out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
        offsets: List[int] = [0]
        for idx, obj in enumerate(objects, start=1):
            offsets.append(len(out))
            out.extend(f"{idx} 0 obj\n".encode("ascii"))
            out.extend(obj)
            out.extend(b"\nendobj\n")

        xref_pos = len(out)
        out.extend(f"xref\n0 {len(objects) + 1}\n".encode("ascii"))
        out.extend(b"0000000000 65535 f \n")
        for off in offsets[1:]:
            out.extend(f"{off:010d} 00000 n \n".encode("ascii"))
        out.extend(
            f"trailer\n<< /Size {len(objects) + 1} /Root {catalog_id} 0 R >>\n"
            f"startxref\n{xref_pos}\n%%EOF\n".encode("ascii")
        )
        return bytes(out)


def _pdf_text(font: str, size: int, x: float, y: float, text: str) -> str:
    return f"BT /{font} {size} Tf {x:.1f} {y:.1f} Td ({_pdf_escape(text)}) Tj ET\n"


# ---------------------------------------------------------------------------
# Tiny deterministic PNG/JPEG image helpers
# ---------------------------------------------------------------------------


def make_png_bytes(width: int = 32, height: int = 24, metadata: Optional[Dict[str, str]] = None) -> bytes:
    img = Image.new("RGB", (width, height), color=(32, 96, 160))
    draw = ImageDraw.Draw(img)
    margin = 4 if min(width, height) >= 16 else 1
    draw.rectangle([margin, margin, width - 1 - margin, height - 1 - margin], outline=(240, 240, 240), width=1)
    buf = io.BytesIO()
    pnginfo = PngImagePlugin.PngInfo()
    if metadata:
        for k, v in metadata.items():
            pnginfo.add_text(k, v)
    img.save(buf, format="PNG", pnginfo=pnginfo, optimize=False)
    return buf.getvalue()


def make_jpeg_with_exif_bytes() -> bytes:
    img = Image.new("RGB", (120, 80), color=(24, 120, 88))
    draw = ImageDraw.Draw(img)
    draw.rectangle([10, 10, 110, 70], outline=(255, 220, 64), width=3)
    draw.line([10, 10, 110, 70], fill=(255, 255, 255), width=2)
    exif = Image.Exif()
    exif[270] = "Synthetic benchmark test photograph"  # ImageDescription
    exif[271] = "MarkItFast"  # Make
    exif[272] = "FixtureCam 1.0"  # Model
    exif[305] = "markitfast-fixture-gen"  # Software
    exif[306] = "2025:01:15 10:30:00"  # DateTime
    exif[315] = "Jane Researcher"  # Artist
    # Exif SubIFD (0x8769)
    exif_ifd = exif.get_ifd(0x8769)
    exif_ifd[36867] = "2025:01:15 10:30:00"  # DateTimeOriginal
    exif_ifd[36868] = "2025:01:15 10:30:00"  # DateTimeDigitized
    # GPS SubIFD (0x8825): 47.6423 N, 122.1369 W
    gps_ifd = exif.get_ifd(0x8825)
    gps_ifd[1] = "N"
    gps_ifd[2] = (
        TiffImagePlugin.IFDRational(47, 1),
        TiffImagePlugin.IFDRational(38, 1),
        TiffImagePlugin.IFDRational(3228, 100),
    )
    gps_ifd[3] = "W"
    gps_ifd[4] = (
        TiffImagePlugin.IFDRational(122, 1),
        TiffImagePlugin.IFDRational(8, 1),
        TiffImagePlugin.IFDRational(1284, 100),
    )
    buf = io.BytesIO()
    img.save(buf, format="JPEG", quality=85, exif=exif)
    return buf.getvalue()


# ---------------------------------------------------------------------------
# Format fixture generators
# ---------------------------------------------------------------------------


def generate_text_fixtures() -> List[Dict[str, Any]]:
    records = []
    write_text(
        "text/sample.txt",
        "MarkItFast Plain Text Fixture\n"
        "==============================\n\n"
        "This fixture contains ASCII prose, UTF-8 accents (café, naïve), "
        "CJK characters (東京), and multiple paragraphs.\n\n"
        "- Item one\n- Item two\n",
    )
    records.append({"path": "text/sample.txt", "format": "text", "kind": "normal"})

    write_text(
        "text/sample_utf16.txt",
        "UTF-16 BOM Sample\nSecond line with café.\n",
        encoding="utf-16",
    )
    records.append({"path": "text/sample_utf16.txt", "format": "text", "kind": "normal"})

    write_bytes("text/empty.txt", b"")
    records.append({"path": "text/empty.txt", "format": "text", "kind": "empty"})
    return records


def generate_csv_fixtures() -> List[Dict[str, Any]]:
    records = []
    # Keep existing tests/fixtures/people.csv untouched!
    records.append({"path": "people.csv", "format": "csv", "kind": "normal"})

    csv_content = (
        "\ufeff"
        "Region,Product,Notes,Revenue\r\n"
        "\r\n"
        "North,\"Widget A\",\"Contains | pipe and \\| escaped\",12500\r\n"
        "South,\"Widget B\",\"Line one\nLine two\",9800\r\n"
        "West,\"Widget C\",Ragged short row\r\n"
        "\r\n"
    )
    write_text("csv/sample.csv", csv_content)
    records.append({"path": "csv/sample.csv", "format": "csv", "kind": "normal"})

    write_bytes("csv/empty.csv", b"")
    records.append({"path": "csv/empty.csv", "format": "csv", "kind": "empty"})

    write_bytes("csv/malformed.csv", b"col1,col2\n\"unterminated quote,123\n\xff\xfe")
    records.append({"path": "csv/malformed.csv", "format": "csv", "kind": "malformed"})
    return records


def generate_json_fixtures() -> List[Dict[str, Any]]:
    records = []
    payload = {
        "project": "markitfast",
        "version": "0.1.0",
        "goals": ["drop-in compatibility", "10x speed", "pure Rust"],
        "metrics": {"quality_target": 0.95, "unicode": "café 日本語"},
    }
    write_text("json/sample.json", json.dumps(payload, indent=2, ensure_ascii=False) + "\n")
    records.append({"path": "json/sample.json", "format": "json", "kind": "normal"})

    write_bytes("json/empty.json", b"")
    records.append({"path": "json/empty.json", "format": "json", "kind": "empty"})

    write_text("json/malformed.json", '{"broken": [1, 2, ')
    records.append({"path": "json/malformed.json", "format": "json", "kind": "malformed"})
    return records


def generate_xml_and_feed_fixtures() -> List[Dict[str, Any]]:
    records = []
    write_text(
        "xml/sample.xml",
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        "<catalog>\n"
        '  <book id="bk101">\n'
        "    <author>Ada Lovelace</author>\n"
        "    <title>Notes on the Analytical Engine</title>\n"
        "    <year>1843</year>\n"
        "  </book>\n"
        "</catalog>\n",
    )
    records.append({"path": "xml/sample.xml", "format": "xml", "kind": "normal"})

    write_bytes("xml/empty.xml", b"")
    records.append({"path": "xml/empty.xml", "format": "xml", "kind": "empty"})

    write_text("xml/malformed.xml", "<catalog><book><unclosed></catalog>")
    records.append({"path": "xml/malformed.xml", "format": "xml", "kind": "malformed"})

    # RSS 2.0
    write_text(
        "rss/sample_rss.xml",
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">\n'
        "  <channel>\n"
        "    <title>MarkItFast Engineering Feed</title>\n"
        "    <link>https://example.org/blog</link>\n"
        "    <description>Release notes and benchmarks.</description>\n"
        "    <item>\n"
        "      <title>Introducing Fast PDF Tables</title>\n"
        "      <pubDate>Mon, 10 Feb 2025 09:00:00 GMT</pubDate>\n"
        "      <description><![CDATA[<p>We shipped <strong>pure Rust</strong> table detection. "
        'See <a href="https://example.org/tables">details</a>.</p>]]></description>\n'
        "      <content:encoded><![CDATA[<ul><li>Bordered tables</li><li>Borderless forms</li></ul>]]></content:encoded>\n"
        "    </item>\n"
        "    <item>\n"
        "      <title>Benchmark Methodology</title>\n"
        "      <pubDate>Tue, 11 Feb 2025 12:00:00 GMT</pubDate>\n"
        "      <description>Reproducible open-corpus timing.</description>\n"
        "    </item>\n"
        "  </channel>\n"
        "</rss>\n",
    )
    records.append({"path": "rss/sample_rss.xml", "format": "rss", "kind": "normal"})

    # Atom 1.0
    write_text(
        "rss/sample_atom.xml",
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://example.org/docs/">\n'
        "  <title>MarkItFast Releases</title>\n"
        "  <subtitle>Automated release stream</subtitle>\n"
        "  <entry>\n"
        "    <title>Milestone 1 Baseline</title>\n"
        "    <updated>2025-02-12T08:30:00Z</updated>\n"
        '    <summary type="text">Pinned MarkItDown v0.1.10 reference with &lt;exact&gt; metrics.</summary>\n'
        '    <content type="html">&lt;p&gt;Read the &lt;a href="spec.html"&gt;compatibility spec&lt;/a&gt;.&lt;/p&gt;</content>\n'
        "  </entry>\n"
        "  <entry>\n"
        "    <title>XHTML Entry</title>\n"
        "    <updated>2025-02-13T10:00:00Z</updated>\n"
        '    <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml"><p>Inline <em>XHTML</em> content.</p></div></content>\n'
        "  </entry>\n"
        "</feed>\n",
    )
    records.append({"path": "rss/sample_atom.xml", "format": "atom", "kind": "normal"})

    write_text("rss/malformed.rss", "<rss><channel><title>Broken")
    records.append({"path": "rss/malformed.rss", "format": "rss", "kind": "malformed"})
    return records


def generate_html_fixtures() -> List[Dict[str, Any]]:
    records = []
    tiny_png_b64 = base64.b64encode(make_png_bytes(8, 8)).decode("ascii")
    write_text(
        "html/sample.html",
        "<!DOCTYPE html>\n"
        '<html lang="en">\n'
        "<head>\n"
        "  <title>MarkItFast HTML Fixture</title>\n"
        "  <style>body { font-family: sans-serif; }</style>\n"
        "  <script>console.log('should be stripped');</script>\n"
        "</head>\n"
        "<body>\n"
        "  <h1>Document Conversion Overview</h1>\n"
        "  <p>This paragraph has <strong>bold</strong>, <em>italic</em>, <u>underlined</u>, "
        "and <del>deleted</del> text plus a <a href=\"https://example.org/docs/my file.html\" title=\"Guide\">guide link</a> "
        "and a <a href=\"javascript:alert(1)\">blocked script link</a>.</p>\n"
        "  <h2>Features</h2>\n"
        "  <ul>\n"
        "    <li><input type=\"checkbox\" checked>Pure Rust default build</li>\n"
        "    <li><input type=\"checkbox\">Optional OCR backend</li>\n"
        "  </ul>\n"
        "  <h2>Comparison Table</h2>\n"
        "  <table>\n"
        "    <thead><tr><th>Format</th><th>Target Speedup</th><th>Quality</th></tr></thead>\n"
        "    <tbody>\n"
        "      <tr><td>DOCX</td><td>20x</td><td>95%+</td></tr>\n"
        "      <tr><td>PDF</td><td>10x</td><td>95%+</td></tr>\n"
        "    </tbody>\n"
        "  </table>\n"
        "  <blockquote><p>Measure twice, optimize once.</p></blockquote>\n"
        "  <pre><code>let md = MarkItFast::new();</code></pre>\n"
        f'  <p><img alt="Inline badge" src="data:image/png;base64,{tiny_png_b64}"></p>\n'
        '  <p><img alt="Lazy photo" src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" data-src="https://example.org/photo.jpg"></p>\n'
        "</body>\n"
        "</html>\n",
    )
    records.append({"path": "html/sample.html", "format": "html", "kind": "normal"})

    write_bytes("html/empty.html", b"")
    records.append({"path": "html/empty.html", "format": "html", "kind": "empty"})

    write_text("html/malformed.html", "<html><body><h1>Unclosed<p>Paragraph <b>bold<tr><td>orphan")
    records.append({"path": "html/malformed.html", "format": "html", "kind": "malformed"})

    # Wikipedia HTML (paired with Wikipedia URL in metadata)
    write_text(
        "html/wikipedia.html",
        "<!DOCTYPE html>\n"
        "<html><head><title>Rust (programming language) - Wikipedia</title></head>\n"
        "<body>\n"
        '  <nav id="mw-panel">Navigation sidebar noise: Create account, Log in, 120 languages</nav>\n'
        '  <h1 id="firstHeading"><span class="mw-page-title-main">Rust (programming language)</span></h1>\n'
        '  <div id="mw-content-text">\n'
        "    <p><strong>Rust</strong> is a general-purpose programming language emphasizing "
        '<a href="/wiki/Memory_safety" title="Memory safety">memory safety</a> and performance.</p>\n'
        "    <h2>History</h2>\n"
        "    <p>Graydon Hoare began designing Rust in 2006.</p>\n"
        "  </div>\n"
        "</body></html>\n",
    )
    records.append(
        {
            "path": "html/wikipedia.html",
            "format": "wikipedia",
            "kind": "normal",
            "url": "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        }
    )

    # Bing SERP HTML
    u_encoded = "a1" + base64.urlsafe_b64encode(b"https://example.org/rust-markdown").decode("ascii").rstrip("=")
    write_text(
        "html/bing_serp.html",
        "<!DOCTYPE html>\n"
        "<html><head><title>rust markdown - Search</title></head><body>\n"
        '  <div class="b_algo">\n'
        f'    <h2><a href="https://www.bing.com/ck/a?u={u_encoded}">Fast Rust Markdown Converter</a></h2>\n'
        '    <p>Convert documents to <strong>Markdown</strong> in pure Rust.</p>\n'
        "  </div>\n"
        "</body></html>\n",
    )
    records.append(
        {
            "path": "html/bing_serp.html",
            "format": "bing_serp",
            "kind": "normal",
            "url": "https://www.bing.com/search?q=rust+markdown",
        }
    )

    # YouTube HTML (metadata only, offline test)
    yt_data = json.dumps(
        {
            "contents": {
                "attributedDescriptionBodyText": {
                    "content": "Synthetic walkthrough of document conversion benchmarks."
                }
            }
        }
    )
    write_text(
        "html/youtube.html",
        "<!DOCTYPE html>\n"
        "<html><head>\n"
        "  <title>MarkItFast Demo Video</title>\n"
        '  <meta itemprop="interactionCount" content="42000">\n'
        '  <meta name="keywords" content="rust, markdown, benchmark">\n'
        '  <meta itemprop="duration" content="PT5M30S">\n'
        f"  <script>var ytInitialData = {yt_data};</script>\n"
        "</head><body><p>Fallback video page</p></body></html>\n",
    )
    records.append(
        {
            "path": "html/youtube.html",
            "format": "youtube",
            "kind": "normal",
            "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        }
    )
    return records


def generate_docx_fixtures() -> List[Dict[str, Any]]:
    records = []
    png_bytes = make_png_bytes(24, 16)

    content_types = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="png" ContentType="image/png"/>'
        '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
        '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
        '<Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>'
        "</Types>"
    )
    root_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
        "</Relationships>"
    )
    doc_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
        '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>'
        '<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/markitfast" TargetMode="External"/>'
        '<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/badge.png"/>'
        "</Relationships>"
    )
    styles_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>'
        '<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style>'
        '<w:style w:type="paragraph" w:styleId="ListParagraph"><w:name w:val="List Paragraph"/></w:style>'
        "</w:styles>"
    )
    numbering_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:abstractNum w:abstractNumId="1">'
        '<w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/></w:lvl>'
        "</w:abstractNum>"
        '<w:abstractNum w:abstractNumId="2">'
        '<w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>'
        "</w:abstractNum>"
        '<w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>'
        '<w:num w:numId="2"><w:abstractNumId w:val="2"/></w:num>'
        "</w:numbering>"
    )
    document_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" '
        'xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" '
        'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
        'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
        'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">'
        "<w:body>"
        '<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Architecture Specification</w:t></w:r></w:p>'
        "<w:p>"
        '<w:r><w:t xml:space="preserve">This document includes </w:t></w:r>'
        "<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"
        '<w:r><w:t xml:space="preserve">, </w:t></w:r>'
        "<w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r>"
        '<w:r><w:t xml:space="preserve">, </w:t></w:r>'
        '<w:r><w:rPr><w:u w:val="single"/></w:rPr><w:t>underlined</w:t></w:r>'
        '<w:r><w:t xml:space="preserve">, </w:t></w:r>'
        "<w:r><w:rPr><w:dstrike/></w:rPr><w:t>deprecated</w:t></w:r>"
        '<w:r><w:t xml:space="preserve">, and a </w:t></w:r>'
        '<w:hyperlink r:id="rId3"><w:r><w:t>project link</w:t></w:r></w:hyperlink>'
        "<w:r><w:t>.</w:t></w:r>"
        "</w:p>"
        '<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Key Goals</w:t></w:r></w:p>'
        '<w:p><w:pPr><w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>'
        "<w:r><w:t>Drop-in Python compatibility</w:t></w:r></w:p>"
        '<w:p><w:pPr><w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>'
        "<w:r><w:t>Pure Rust default features</w:t></w:r></w:p>"
        '<w:p><w:pPr><w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr>'
        "<w:r><w:t>First numbered step</w:t></w:r></w:p>"
        '<w:p><w:pPr><w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr>'
        "<w:r><w:t>Second numbered step</w:t></w:r></w:p>"
        '<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Performance Targets</w:t></w:r></w:p>'
        "<w:tbl>"
        "<w:tr><w:trPr><w:tblHeader/></w:trPr>"
        "<w:tc><w:p><w:r><w:t>Format</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>Speedup</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>Quality</w:t></w:r></w:p></w:tc>"
        "</w:tr>"
        "<w:tr>"
        "<w:tc><w:p><w:r><w:t>DOCX</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>20x</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>95%</w:t></w:r></w:p></w:tc>"
        "</w:tr>"
        "<w:tr>"
        "<w:tc><w:p><w:r><w:t>PDF</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>10x</w:t></w:r></w:p></w:tc>"
        "<w:tc><w:p><w:r><w:t>95%</w:t></w:r></w:p></w:tc>"
        "</w:tr>"
        "</w:tbl>"
        "<w:p>"
        '<w:r><w:t xml:space="preserve">Equation example: </w:t></w:r>'
        "<m:oMath><m:r><m:t>E=m</m:t></m:r><m:sSup><m:e><m:r><m:t>c</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"
        "</w:p>"
        "<w:p><w:r><w:drawing><wp:inline>"
        '<wp:docPr id="1" name="Badge" descr="Sample embedded badge"/>'
        '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">'
        "<pic:pic><pic:nvPicPr><pic:cNvPr id=\"0\" name=\"badge.png\"/><pic:cNvPicPr/></pic:nvPicPr>"
        '<pic:blipFill><a:blip r:embed="rId4"/></pic:blipFill>'
        "<pic:spPr/></pic:pic>"
        "</a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"
        "</w:body></w:document>"
    )

    sample_docx = make_deterministic_zip(
        [
            ("[Content_Types].xml", content_types.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("_rels/.rels", root_rels.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/_rels/document.xml.rels", doc_rels.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/styles.xml", styles_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/numbering.xml", numbering_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/document.xml", document_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/media/badge.png", png_bytes, zipfile.ZIP_DEFLATED),
        ]
    )
    write_bytes("docx/sample.docx", sample_docx)
    records.append({"path": "docx/sample.docx", "format": "docx", "kind": "normal"})

    empty_doc_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>'
    )
    empty_docx = make_deterministic_zip(
        [
            ("[Content_Types].xml", content_types.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("_rels/.rels", root_rels.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("word/document.xml", empty_doc_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
        ]
    )
    write_bytes("docx/empty.docx", empty_docx)
    records.append({"path": "docx/empty.docx", "format": "docx", "kind": "empty"})

    write_bytes("docx/malformed.docx", b"PK\x03\x04corrupt-docx-payload")
    records.append({"path": "docx/malformed.docx", "format": "docx", "kind": "malformed"})
    return records


def generate_pptx_fixtures() -> List[Dict[str, Any]]:
    records = []
    prs = Presentation()
    prs.core_properties.created = FIXED_DT
    prs.core_properties.modified = FIXED_DT
    prs.core_properties.author = "MarkItFast Suite"

    # Slide 1: Title + bullet content
    slide1 = prs.slides.add_slide(prs.slide_layouts[1])
    slide1.shapes.title.text = "Quarterly Benchmark Review"
    tf = slide1.placeholders[1].text_frame
    tf.text = "Pure Rust architecture"
    p = tf.add_paragraph()
    p.text = "Drop-in Python API compatibility"
    slide1.notes_slide.notes_text_frame.text = "Speaker note for slide one."

    # Slide 2: Title + Table + Notes
    slide2 = prs.slides.add_slide(prs.slide_layouts[5])
    slide2.shapes.title.text = "Throughput Results"
    table_shape = slide2.shapes.add_table(3, 3, Inches(0.8), Inches(1.8), Inches(8.0), Inches(2.2))
    table = table_shape.table
    table_rows = [
        ["Format", "Reference (ms)", "Target (ms)"],
        ["DOCX", "45.0", "2.0"],
        ["XLSX", "60.0", "2.5"],
    ]
    for r, row in enumerate(table_rows):
        for c, val in enumerate(row):
            table.cell(r, c).text = val
    slide2.notes_slide.notes_text_frame.text = "Highlight 20x Office speedup."

    # Slide 3: Title + Image + Chart
    slide3 = prs.slides.add_slide(prs.slide_layouts[5])
    slide3.shapes.title.text = "Visuals and Chart"
    pic_bytes = io.BytesIO(make_jpeg_with_exif_bytes())
    pic = slide3.shapes.add_picture(pic_bytes, Inches(0.8), Inches(1.8), width=Inches(2.5))
    pic._element._nvXxPr.cNvPr.set("descr", "Benchmark test diagram")

    chart_data = CategoryChartData()
    chart_data.categories = ["Q1", "Q2", "Q3"]
    chart_data.add_series("Throughput", (120, 240, 360))
    chart_shape = slide3.shapes.add_chart(
        XL_CHART_TYPE.COLUMN_CLUSTERED, Inches(4.0), Inches(1.8), Inches(4.5), Inches(3.2), chart_data
    )
    chart_shape.chart.has_title = True
    chart_shape.chart.chart_title.text_frame.text = "Quarterly Throughput"

    raw_pptx = io.BytesIO()
    prs.save(raw_pptx)
    write_bytes("pptx/sample.pptx", normalize_zip_bytes(raw_pptx.getvalue()))
    records.append({"path": "pptx/sample.pptx", "format": "pptx", "kind": "normal"})

    # Empty PPTX
    empty_prs = Presentation()
    empty_prs.core_properties.created = FIXED_DT
    empty_prs.core_properties.modified = FIXED_DT
    empty_prs.core_properties.author = "MarkItFast Suite"
    raw_empty = io.BytesIO()
    empty_prs.save(raw_empty)
    write_bytes("pptx/empty.pptx", normalize_zip_bytes(raw_empty.getvalue()))
    records.append({"path": "pptx/empty.pptx", "format": "pptx", "kind": "empty"})

    write_bytes("pptx/malformed.pptx", b"PK\x03\x04corrupt-pptx-payload")
    records.append({"path": "pptx/malformed.pptx", "format": "pptx", "kind": "malformed"})
    return records


def generate_xlsx_and_xls_fixtures() -> List[Dict[str, Any]]:
    records = []
    # Multi-sheet XLSX
    wb = openpyxl.Workbook()
    wb.properties.created = FIXED_DT_NAIVE
    wb.properties.modified = FIXED_DT_NAIVE
    wb.properties.creator = "MarkItFast Suite"
    ws1 = wb.active
    ws1.title = "Summary"
    ws1.append(["Metric", "Value", "Unit"])
    ws1.append(["Documents", 1250, "files"])
    ws1.append(["Median Latency", 1.85, "ms"])
    ws1.append(["Notes", "A | B", "text"])

    ws2 = wb.create_sheet("Quarterly_Data")
    ws2.append(["Quarter", "Revenue", "Growth"])
    ws2.append(["2024-Q1", 100000, 0.12])
    ws2.append(["2024-Q2", 118000, 0.18])
    ws2.append(["2024-Q3", 142000, 0.20])

    buf = io.BytesIO()
    wb.save(buf)
    write_bytes("xlsx/sample.xlsx", normalize_zip_bytes(buf.getvalue()))
    records.append({"path": "xlsx/sample.xlsx", "format": "xlsx", "kind": "normal"})

    empty_wb = openpyxl.Workbook()
    empty_wb.properties.created = FIXED_DT_NAIVE
    empty_wb.properties.modified = FIXED_DT_NAIVE
    empty_wb.properties.creator = "MarkItFast Suite"
    buf_empty = io.BytesIO()
    empty_wb.save(buf_empty)
    write_bytes("xlsx/empty.xlsx", normalize_zip_bytes(buf_empty.getvalue()))
    records.append({"path": "xlsx/empty.xlsx", "format": "xlsx", "kind": "empty"})

    write_bytes("xlsx/malformed.xlsx", b"PK\x03\x04corrupt-xlsx")
    records.append({"path": "xlsx/malformed.xlsx", "format": "xlsx", "kind": "malformed"})

    # Binary BIFF8 XLS (pure Python CFB + BIFF8)
    xls_bytes = build_biff8_xls(
        [
            (
                "Summary",
                [
                    ["Item", "Quantity", "Price"],
                    ["Widget", 10, 19.5],
                    ["Gadget", 4, 42.0],
                ],
            ),
            (
                "Regions",
                [
                    ["Region", "Active"],
                    ["North", 12],
                    ["South", 8],
                ],
            ),
        ]
    )
    write_bytes("xls/sample.xls", xls_bytes)
    records.append({"path": "xls/sample.xls", "format": "xls", "kind": "normal"})

    write_bytes("xls/empty.xls", build_biff8_xls([("EmptySheet", [])]))
    records.append({"path": "xls/empty.xls", "format": "xls", "kind": "empty"})

    write_bytes("xls/malformed.xls", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1corrupt-xls")
    records.append({"path": "xls/malformed.xls", "format": "xls", "kind": "malformed"})
    return records


def generate_epub_fixtures() -> List[Dict[str, Any]]:
    records = []
    container_xml = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">\n'
        "  <rootfiles>\n"
        '    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>\n'
        "  </rootfiles>\n"
        "</container>\n"
    )
    content_opf = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="bookid">\n'
        '  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">\n'
        "    <dc:title>The Rust Document Handbook</dc:title>\n"
        "    <dc:creator>Ada Author</dc:creator>\n"
        "    <dc:creator>Grace Editor</dc:creator>\n"
        "    <dc:language>en</dc:language>\n"
        "    <dc:publisher>MarkItFast Press</dc:publisher>\n"
        "    <dc:date>2025-01-15</dc:date>\n"
        "    <dc:description>A synthetic EPUB fixture with chapters and metadata.</dc:description>\n"
        '    <dc:identifier id="bookid">urn:uuid:11111111-2222-3333-4444-555555555555</dc:identifier>\n'
        "  </metadata>\n"
        "  <manifest>\n"
        '    <item id="ch1" href="chapter1.xhtml" media-type="application/xhtml+xml"/>\n'
        '    <item id="ch2" href="chapter%202.xhtml" media-type="application/xhtml+xml"/>\n'
        "  </manifest>\n"
        "  <spine>\n"
        '    <itemref idref="ch1"/>\n'
        '    <itemref idref="ch2"/>\n'
        "  </spine>\n"
        "</package>\n"
    )
    ch1 = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter 1</title></head><body>\n'
        "  <h1>Chapter 1: Foundations</h1>\n"
        "  <p>This chapter introduces <strong>fast</strong> parsing with <em>zero</em> panics.</p>\n"
        "  <ul><li>Bounded reads</li><li>Deterministic tests</li></ul>\n"
        "</body></html>\n"
    )
    ch2 = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter 2</title></head><body>\n'
        "  <h1>Chapter 2: Advanced Formats</h1>\n"
        "  <blockquote><p>Always validate untrusted archives.</p></blockquote>\n"
        '  <p>See <a href="https://example.org/epub">EPUB notes</a>.</p>\n'
        "</body></html>\n"
    )
    sample_epub = make_deterministic_zip(
        [
            ("mimetype", b"application/epub+zip", zipfile.ZIP_STORED),
            ("META-INF/container.xml", container_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("OEBPS/content.opf", content_opf.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("OEBPS/chapter1.xhtml", ch1.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("OEBPS/chapter 2.xhtml", ch2.encode("utf-8"), zipfile.ZIP_DEFLATED),
        ]
    )
    write_bytes("epub/sample.epub", sample_epub)
    records.append({"path": "epub/sample.epub", "format": "epub", "kind": "normal"})

    empty_opf = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<package xmlns="http://www.idpf.org/2007/opf" version="3.0">'
        '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"/>'
        "<manifest/><spine/></package>"
    )
    empty_epub = make_deterministic_zip(
        [
            ("mimetype", b"application/epub+zip", zipfile.ZIP_STORED),
            ("META-INF/container.xml", container_xml.encode("utf-8"), zipfile.ZIP_DEFLATED),
            ("OEBPS/content.opf", empty_opf.encode("utf-8"), zipfile.ZIP_DEFLATED),
        ]
    )
    write_bytes("epub/empty.epub", empty_epub)
    records.append({"path": "epub/empty.epub", "format": "epub", "kind": "empty"})

    write_bytes("epub/malformed.epub", b"PK\x03\x04corrupt-epub")
    records.append({"path": "epub/malformed.epub", "format": "epub", "kind": "malformed"})
    return records


def generate_ipynb_fixtures() -> List[Dict[str, Any]]:
    records = []
    nb = {
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": {"display_name": "Python 3", "language": "python", "name": "python3"},
            "language_info": {"name": "python", "version": "3.12"},
        },
        "cells": [
            {
                "cell_type": "markdown",
                "metadata": {},
                "source": ["# Benchmark Analysis Notebook\n", "\n", "Summary of conversion timings."],
            },
            {
                "cell_type": "code",
                "execution_count": 1,
                "metadata": {},
                "source": ["import statistics\n", "latencies_ms = [1.2, 1.4, 1.3]\n", 'print(f"median={statistics.median(latencies_ms):.2f}ms")'],
                "outputs": [
                    {"output_type": "stream", "name": "stdout", "text": ["median=1.30ms\n"]},
                    {
                        "output_type": "execute_result",
                        "execution_count": 1,
                        "metadata": {},
                        "data": {"text/plain": ["1.3"]},
                    },
                ],
            },
            {
                "cell_type": "raw",
                "metadata": {},
                "source": ["Raw metadata block: dataset=synthetic-v1"],
            },
        ],
    }
    write_text("ipynb/sample.ipynb", json.dumps(nb, indent=2) + "\n")
    records.append({"path": "ipynb/sample.ipynb", "format": "ipynb", "kind": "normal"})

    empty_nb = {"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": []}
    write_text("ipynb/empty.ipynb", json.dumps(empty_nb) + "\n")
    records.append({"path": "ipynb/empty.ipynb", "format": "ipynb", "kind": "empty"})

    write_text("ipynb/malformed.ipynb", '{"nbformat": 4, "cells": [not-valid-json')
    records.append({"path": "ipynb/malformed.ipynb", "format": "ipynb", "kind": "malformed"})
    return records


def generate_zip_fixtures() -> List[Dict[str, Any]]:
    records = []
    inner_zip = make_deterministic_zip(
        [
            ("inner/note.txt", b"Hello from nested archive.\n", zipfile.ZIP_DEFLATED),
            ("inner/data.json", b'{"nested": true, "level": 2}\n', zipfile.ZIP_DEFLATED),
        ]
    )
    outer_zip = make_deterministic_zip(
        [
            ("docs/readme.txt", b"Top-level readme inside ZIP.\n", zipfile.ZIP_DEFLATED),
            ("data/items.csv", b"item,count\napple,3\npear,5\n", zipfile.ZIP_DEFLATED),
            ("web/page.html", b"<html><body><h2>Embedded Page</h2><p>Works recursively.</p></body></html>", zipfile.ZIP_DEFLATED),
            ("nested/inner.zip", inner_zip, zipfile.ZIP_DEFLATED),
        ]
    )
    write_bytes("zip/sample.zip", outer_zip)
    records.append({"path": "zip/sample.zip", "format": "zip", "kind": "normal"})

    # Nested depth edge case (18 levels deep: exceeds both markitfast default 8 and markitdown default 16)
    nested = make_deterministic_zip([("leaf.txt", b"Reached depth 18.\n", zipfile.ZIP_DEFLATED)])
    for depth in range(17, 0, -1):
        nested = make_deterministic_zip([(f"level_{depth}.zip", nested, zipfile.ZIP_DEFLATED)])
    write_bytes("zip/nested_deep.zip", nested)
    records.append(
        {
            "path": "zip/nested_deep.zip",
            "format": "zip",
            "kind": "limit",
            "expected_error": "ArchiveLimitExceeded",
        }
    )

    # Safe ZIP bomb ratio/metadata test: 2 MiB of zeros deflated to ~2 KiB (ratio ~1000:1 > 100:1)
    bomb_zip = make_deterministic_zip([("zeros.txt", b"\x00" * (2 * 1024 * 1024), zipfile.ZIP_DEFLATED)])
    write_bytes("zip/zip_bomb_metadata.zip", bomb_zip)
    records.append(
        {
            "path": "zip/zip_bomb_metadata.zip",
            "format": "zip",
            "kind": "limit",
            "expected_error": "ArchiveLimitExceeded",
        }
    )

    write_bytes("zip/empty.zip", make_deterministic_zip([]))
    records.append({"path": "zip/empty.zip", "format": "zip", "kind": "empty"})

    write_bytes("zip/malformed.zip", b"PK\x03\x04truncated-zip-archive")
    records.append({"path": "zip/malformed.zip", "format": "zip", "kind": "malformed"})
    return records


def generate_msg_fixtures() -> List[Dict[str, Any]]:
    records = []
    write_bytes(
        "msg/sample.msg",
        build_outlook_msg(
            sender="alice@example.org",
            to="bob@example.org",
            subject="Milestone 1 Benchmark Ready",
            body="Hi Bob,\n\nThe synthetic Outlook MSG fixture is ready for testing.\n\nBest,\nAlice",
        ),
    )
    records.append({"path": "msg/sample.msg", "format": "msg", "kind": "normal"})

    write_bytes(
        "msg/sample_ansi.msg",
        build_outlook_msg(
            sender="claire@example.org",
            to="team@example.org",
            subject="Résumé Review",
            body="Bonjour — voici le résumé du projet.",
            ansi_codepage=1252,
        ),
    )
    records.append({"path": "msg/sample_ansi.msg", "format": "msg", "kind": "normal"})

    write_bytes(
        "msg/empty.msg",
        build_outlook_msg(sender="", to="", subject="", body=""),
    )
    records.append({"path": "msg/empty.msg", "format": "msg", "kind": "empty"})

    write_bytes("msg/malformed.msg", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1corrupt-msg")
    records.append({"path": "msg/malformed.msg", "format": "msg", "kind": "malformed"})
    return records


def generate_pdf_fixtures() -> Tuple[List[Dict[str, Any]], Dict[str, Any]]:
    records = []
    ground_truth: Dict[str, Any] = {}

    # 1. Multi-page prose PDF (with MasterFormat partial numbering)
    pdf_prose = PdfBuilder()
    p1 = "".join(
        [
            _pdf_text("F2", 18, 72, 720, "MarkItFast Technical Whitepaper"),
            _pdf_text("F2", 13, 72, 684, "1. Executive Summary"),
            _pdf_text("F1", 11, 72, 662, "Document conversion pipelines transform heterogeneous files into clean"),
            _pdf_text("F1", 11, 72, 646, "Markdown suitable for retrieval-augmented generation and LLM indexing."),
            _pdf_text("F1", 11, 72, 622, "This multi-page synthetic fixture exercises headings, wrapped prose,"),
            _pdf_text("F1", 11, 72, 606, "and MasterFormat partial section numbering across pages."),
            _pdf_text("F2", 13, 72, 570, "2. Specification Clauses"),
            _pdf_text("F1", 11, 72, 548, ".1"),
            _pdf_text("F1", 11, 72, 532, "All parsers must bound memory allocations on untrusted input streams."),
            _pdf_text("F1", 11, 72, 508, ".2"),
            _pdf_text("F1", 11, 72, 492, "Default Cargo features must remain pure Rust with zero C dependencies."),
        ]
    )
    p2 = "".join(
        [
            _pdf_text("F2", 13, 72, 720, "3. Conclusion"),
            _pdf_text("F1", 11, 72, 696, "Consistent benchmark harnesses enable objective quality and latency"),
            _pdf_text("F1", 11, 72, 680, "tracking across every release candidate milestone."),
        ]
    )
    pdf_prose.add_page(p1)
    pdf_prose.add_page(p2)
    write_bytes("pdf/sample_prose.pdf", pdf_prose.build())
    records.append({"path": "pdf/sample_prose.pdf", "format": "pdf", "kind": "normal"})

    # 2. Multi-column PDF (reading order: left column before right column)
    pdf_mc = PdfBuilder()
    left_lines = [
        "Left column paragraph one introduces",
        "the dual-column reading order test",
        "used to evaluate layout reconstruction.",
        "",
        "Left column paragraph two must appear",
        "completely before the right column",
        "begins in the output Markdown.",
    ]
    right_lines = [
        "Right column paragraph three follows",
        "after the left column finishes reading",
        "from top to bottom on the page.",
        "",
        "Right column paragraph four verifies",
        "that interleaved line merging does",
        "not corrupt multi-column prose.",
    ]
    mc_ops = [_pdf_text("F2", 16, 72, 726, "Two-Column Academic Layout Test")]
    y = 684.0
    for line in left_lines:
        if line:
            mc_ops.append(_pdf_text("F1", 11, 72, y, line))
        y -= 18.0
    y = 684.0
    for line in right_lines:
        if line:
            mc_ops.append(_pdf_text("F1", 11, 324, y, line))
        y -= 18.0
    pdf_mc.add_page("".join(mc_ops))
    write_bytes("pdf/sample_multicolumn.pdf", pdf_mc.build())
    records.append({"path": "pdf/sample_multicolumn.pdf", "format": "pdf", "kind": "normal"})
    ground_truth["pdf/sample_multicolumn.pdf"] = {
        "reading_order_phrases": [
            "Two-Column Academic Layout Test",
            "Left column paragraph one introduces",
            "the dual-column reading order test",
            "used to evaluate layout reconstruction.",
            "Left column paragraph two must appear",
            "completely before the right column",
            "begins in the output Markdown.",
            "Right column paragraph three follows",
            "after the left column finishes reading",
            "from top to bottom on the page.",
            "Right column paragraph four verifies",
            "that interleaved line merging does",
            "not corrupt multi-column prose.",
        ]
    }

    # 3. PDF with bordered (vector-ruled) table
    bordered_rows = [
        ["Department", "Headcount", "Budget (USD)", "Status"],
        ["Engineering", "42", "$4,200,000", "Approved"],
        ["Research", "18", "$2,150,000", "Approved"],
        ["Operations", "15", "$1,300,000", "Pending"],
        ["Security", "11", "$1,450,000", "Approved"],
    ]
    pdf_bt = PdfBuilder()
    col_x = [72.0, 200.0, 300.0, 420.0, 540.0]
    row_top = 640.0
    row_h = 26.0
    bt_ops = [
        _pdf_text("F2", 16, 72, 720, "FY2025 Departmental Budget Report"),
        _pdf_text("F1", 11, 72, 686, "Summary of approved and pending budgets across divisions:"),
        "0.8 w\n",
    ]
    # Draw horizontal grid lines
    for r in range(len(bordered_rows) + 1):
        ry = row_top - r * row_h
        bt_ops.append(f"{col_x[0]:.1f} {ry:.1f} m {col_x[-1]:.1f} {ry:.1f} l S\n")
    # Draw vertical grid lines
    bottom_y = row_top - len(bordered_rows) * row_h
    for cx in col_x:
        bt_ops.append(f"{cx:.1f} {row_top:.1f} m {cx:.1f} {bottom_y:.1f} l S\n")
    # Place cell text
    for r, row in enumerate(bordered_rows):
        ty = row_top - r * row_h - 17.0
        font = "F2" if r == 0 else "F1"
        for c, cell in enumerate(row):
            bt_ops.append(_pdf_text(font, 10, col_x[c] + 8.0, ty, cell))
    bt_ops.append(_pdf_text("F1", 11, 72, bottom_y - 30.0, "Total requested budget across all four divisions is $9,100,000."))
    pdf_bt.add_page("".join(bt_ops))
    write_bytes("pdf/sample_bordered_table.pdf", pdf_bt.build())
    records.append({"path": "pdf/sample_bordered_table.pdf", "format": "pdf", "kind": "normal"})
    ground_truth["pdf/sample_bordered_table.pdf"] = {"tables": [bordered_rows]}

    # 4. PDF with borderless whitespace-aligned table (invoice style)
    borderless_rows = [
        ["SKU", "Description", "Qty", "Unit Price", "Line Total"],
        ["A-101", "Rust Core License", "2", "$500.00", "$1,000.00"],
        ["B-204", "PDF Table Module", "1", "$750.00", "$750.00"],
        ["C-309", "Benchmark Suite", "4", "$125.00", "$500.00"],
        ["D-412", "Support Package", "1", "$600.00", "$600.00"],
    ]
    pdf_bl = PdfBuilder()
    bl_col_x = [72.0, 140.0, 290.0, 350.0, 450.0]
    bl_ops = [
        _pdf_text("F2", 16, 72, 720, "INVOICE #INV-2025-0042"),
        _pdf_text("F1", 10, 72, 696, "Customer: Acme Analytics Corp"),
        _pdf_text("F1", 10, 72, 680, "Date: 2025-02-01"),
    ]
    y = 640.0
    for r, row in enumerate(borderless_rows):
        font = "F2" if r == 0 else "F1"
        for c, cell in enumerate(row):
            bl_ops.append(_pdf_text(font, 10, bl_col_x[c], y, cell))
        y -= 22.0
    bl_ops.append(_pdf_text("F2", 11, 350, y - 16.0, "GRAND TOTAL: $2,850.00"))
    pdf_bl.add_page("".join(bl_ops))
    write_bytes("pdf/sample_borderless_table.pdf", pdf_bl.build())
    records.append({"path": "pdf/sample_borderless_table.pdf", "format": "pdf", "kind": "normal"})
    ground_truth["pdf/sample_borderless_table.pdf"] = {"tables": [borderless_rows]}

    # 5. Prose-heavy report page with an embedded compact bordered table
    #    (exercises table detection when table rows are <20% of the page, where
    #    pure word-ratio heuristics miss the table).
    mixed_rows = [
        ["Metric", "Baseline", "Target"],
        ["Latency (ms)", "18.5", "1.5"],
        ["Memory (MB)", "94.0", "12.0"],
        ["Cell F1 (%)", "78.0", "98.0"],
    ]
    pdf_mix = PdfBuilder()
    mix_ops = [
        _pdf_text("F2", 15, 72, 730, "Executive Benchmark Report"),
    ]
    prose_lines = [
        "1. Background and Motivation",
        "Organizations increasingly feed technical reports, financial filings, and engineering",
        "specifications into retrieval-augmented generation pipelines. Most pages consist",
        "primarily of narrative prose interspersed with compact summary tables.",
        "Heuristic extractors that only trigger table parsing when tabular rows dominate",
        "a page frequently flatten embedded summary tables into unstructured lines.",
        "2. Methodology",
        "Every tool in our benchmark suite is executed under matched startup conditions,",
        "measuring median latency, p95 latency, peak resident set size, and structured",
        "Markdown quality against both reference goldens and exact cell ground truth.",
        "All synthetic fixtures and real-world corpus items are open-licensed and hashed",
        "with SHA-256 digests so anyone can independently reproduce every number.",
        "3. Key Summary Metrics",
        "The table below summarizes our release-candidate acceptance criteria:",
    ]
    y = 702.0
    for ln in prose_lines:
        font = "F2" if ln[0].isdigit() and ln[1] == "." else "F1"
        mix_ops.append(_pdf_text(font, 10, 72, y, ln))
        y -= 16.0
    # Draw compact vector-bordered table below the prose
    m_col_x = [72.0, 230.0, 350.0, 470.0]
    m_top = y - 10.0
    m_rh = 22.0
    mix_ops.append("0.8 w\n")
    for r in range(len(mixed_rows) + 1):
        ry = m_top - r * m_rh
        mix_ops.append(f"{m_col_x[0]:.1f} {ry:.1f} m {m_col_x[-1]:.1f} {ry:.1f} l S\n")
    m_bot = m_top - len(mixed_rows) * m_rh
    for cx in m_col_x:
        mix_ops.append(f"{cx:.1f} {m_top:.1f} m {cx:.1f} {m_bot:.1f} l S\n")
    for r, row in enumerate(mixed_rows):
        ty = m_top - r * m_rh - 15.0
        font = "F2" if r == 0 else "F1"
        for c, cell in enumerate(row):
            mix_ops.append(_pdf_text(font, 10, m_col_x[c] + 8.0, ty, cell))
    # Trailing prose lines
    y = m_bot - 24.0
    for ln in [
        "4. Next Steps",
        "Remaining milestones validate cross-platform wheels, fuzz testing on untrusted",
        "archives and PDF streams, and full compatibility with upstream pytest vectors.",
        "Any regression below 95% reference quality or 10x speedup blocks release.",
    ]:
        font = "F2" if ln[0].isdigit() and ln[1] == "." else "F1"
        mix_ops.append(_pdf_text(font, 10, 72, y, ln))
        y -= 16.0
    pdf_mix.add_page("".join(mix_ops))
    write_bytes("pdf/sample_mixed_prose_table.pdf", pdf_mix.build())
    records.append({"path": "pdf/sample_mixed_prose_table.pdf", "format": "pdf", "kind": "normal"})
    ground_truth["pdf/sample_mixed_prose_table.pdf"] = {"tables": [mixed_rows]}

    # 6. Scanned / image-only PDF (embedded raster image, no text operators)
    scan_w, scan_h = 240, 80
    scan_img = Image.new("RGB", (scan_w, scan_h), color=(250, 250, 250))
    draw = ImageDraw.Draw(scan_img)
    draw.rectangle([4, 4, scan_w - 5, scan_h - 5], outline=(40, 40, 40), width=2)
    draw.text((16, 28), "SCANNED PAGE NO TEXT LAYER", fill=(20, 20, 20))
    pdf_scan = PdfBuilder()
    pdf_scan.add_page(
        f"q {scan_w * 2} 0 0 {scan_h * 2} 66 560 cm /Im1 Do Q\n",
        xobjects={"Im1": (scan_w, scan_h, scan_img.tobytes())},
    )
    write_bytes("pdf/sample_scanned_image.pdf", pdf_scan.build())
    records.append({"path": "pdf/sample_scanned_image.pdf", "format": "pdf", "kind": "edge"})

    # 6. Empty PDF & Malformed PDF
    pdf_empty = PdfBuilder()
    pdf_empty.add_page("")
    write_bytes("pdf/empty.pdf", pdf_empty.build())
    records.append({"path": "pdf/empty.pdf", "format": "pdf", "kind": "empty"})

    write_bytes("pdf/malformed.pdf", b"%PDF-1.4\n1 0 obj\n<< /Broken /Stream\n%%EOF\n")
    records.append({"path": "pdf/malformed.pdf", "format": "pdf", "kind": "malformed"})

    return records, ground_truth


def generate_image_and_audio_fixtures() -> List[Dict[str, Any]]:
    records = []
    # JPEG with EXIF
    write_bytes("image/sample_exif.jpg", make_jpeg_with_exif_bytes())
    records.append({"path": "image/sample_exif.jpg", "format": "image", "kind": "normal"})

    # PNG with tEXt metadata
    write_bytes(
        "image/sample_meta.png",
        make_png_bytes(
            96,
            64,
            metadata={
                "Title": "MarkItFast Sample PNG",
                "Author": "Jane Researcher",
                "Description": "Synthetic PNG fixture with text metadata chunks",
                "Creation Time": "2025-01-15T10:30:00Z",
            },
        ),
    )
    records.append({"path": "image/sample_meta.png", "format": "image", "kind": "normal"})

    write_bytes("image/malformed.jpg", b"\xFF\xD8\xFF\xE0truncated-jpeg")
    records.append({"path": "image/malformed.jpg", "format": "image", "kind": "malformed"})

    write_bytes("image/malformed.png", b"\x89PNG\r\n\x1a\ntruncated-png")
    records.append({"path": "image/malformed.png", "format": "image", "kind": "malformed"})

    # Deterministic WAV (0.5s 16kHz 16-bit mono 440Hz tone) + RIFF LIST/INFO tags
    buf = io.BytesIO()
    sample_rate = 16000
    num_frames = sample_rate // 2
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        frames = bytearray()
        for i in range(num_frames):
            val = int(12000 * math.sin(2.0 * math.pi * 440.0 * i / sample_rate))
            frames.extend(struct.pack("<h", val))
        wf.writeframes(bytes(frames))

    # Append RIFF LIST/INFO metadata chunk and update RIFF total size
    wav_bytes = bytearray(buf.getvalue())
    info_chunks = bytearray(b"INFO")
    for fourcc, val in (
        (b"INAM", b"MarkItFast Tone Fixture\x00"),
        (b"IART", b"MarkItFast Suite\x00"),
        (b"IPRD", b"Synthetic Audio\x00"),
        (b"ICRD", b"2025-01-15\x00"),
    ):
        pad = b"\x00" if len(val) % 2 else b""
        info_chunks.extend(fourcc + struct.pack("<I", len(val)) + val + pad)
    list_chunk = b"LIST" + struct.pack("<I", len(info_chunks)) + bytes(info_chunks)
    wav_bytes.extend(list_chunk)
    struct.pack_into("<I", wav_bytes, 4, len(wav_bytes) - 8)
    write_bytes("audio/sample.wav", bytes(wav_bytes))
    records.append({"path": "audio/sample.wav", "format": "audio", "kind": "normal"})

    # Empty valid WAV (0 frames)
    ebuf = io.BytesIO()
    with wave.open(ebuf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(16000)
        wf.writeframes(b"")
    write_bytes("audio/empty.wav", ebuf.getvalue())
    records.append({"path": "audio/empty.wav", "format": "audio", "kind": "empty"})

    write_bytes("audio/malformed.wav", b"RIFF\x10\x00\x00\x00WAVEtrunc")
    records.append({"path": "audio/malformed.wav", "format": "audio", "kind": "malformed"})
    return records


def write_notice_md(all_records: List[Dict[str, Any]]) -> None:
    lines = [
        "# Test Fixtures Notice & Licenses",
        "",
        "All files under `tests/fixtures/` are redistributable under the repository's",
        "**MIT License** (see [LICENSE](../../LICENSE)).",
        "",
        "- `people.csv`: original synthetic fixture included with `markitfast`.",
        "- All other fixtures in subdirectories (`text/`, `csv/`, `json/`, `xml/`, `rss/`,",
        "  `html/`, `docx/`, `pptx/`, `xlsx/`, `xls/`, `epub/`, `ipynb/`, `zip/`, `msg/`,",
        "  `pdf/`, `image/`, `audio/`) are **100% synthetic, deterministic files** generated",
        "  by [`benchmarks/generate_fixtures.py`](../../benchmarks/generate_fixtures.py).",
        "- No proprietary or third-party upstream MarkItDown test files are committed here.",
        "  For larger real-world open-licensed benchmark documents (Public Domain / CC0 /",
        "  CC-BY / MIT / Apache-2.0), see [`benchmarks/corpus_manifest.json`](../../benchmarks/corpus_manifest.json)",
        "  and [`benchmarks/fetch_corpus.py`](../../benchmarks/fetch_corpus.py).",
        "",
        "## Fixture Inventory",
        "",
        "| Path | Format | Kind | Size (bytes) |",
        "|---|---|---|---:|",
    ]
    for rec in sorted(all_records, key=lambda r: r["path"]):
        size = (FIXTURES_DIR / rec["path"]).stat().st_size
        lines.append(f"| `{rec['path']}` | {rec['format']} | {rec['kind']} | {size} |")
    lines.append("")
    write_text("NOTICE.md", "\n".join(lines))


def main() -> None:
    all_records: List[Dict[str, Any]] = []
    all_records.extend(generate_text_fixtures())
    all_records.extend(generate_csv_fixtures())
    all_records.extend(generate_json_fixtures())
    all_records.extend(generate_xml_and_feed_fixtures())
    all_records.extend(generate_html_fixtures())
    all_records.extend(generate_docx_fixtures())
    all_records.extend(generate_pptx_fixtures())
    all_records.extend(generate_xlsx_and_xls_fixtures())
    all_records.extend(generate_epub_fixtures())
    all_records.extend(generate_ipynb_fixtures())
    all_records.extend(generate_zip_fixtures())
    all_records.extend(generate_msg_fixtures())
    pdf_records, pdf_gt = generate_pdf_fixtures()
    all_records.extend(pdf_records)
    all_records.extend(generate_image_and_audio_fixtures())

    # Enrich manifest with exact byte sizes
    for rec in all_records:
        rec["bytes"] = (FIXTURES_DIR / rec["path"]).stat().st_size

    write_text(
        "manifest.json",
        json.dumps({"fixtures": all_records}, indent=2, sort_keys=False) + "\n",
    )
    write_notice_md(all_records)

    BENCHMARKS_DIR.mkdir(parents=True, exist_ok=True)
    (BENCHMARKS_DIR / "pdf_table_ground_truth.json").write_text(
        json.dumps(pdf_gt, indent=2) + "\n", encoding="utf-8"
    )
    print(f"Generated {len(all_records)} fixtures under {FIXTURES_DIR}")


if __name__ == "__main__":
    main()
