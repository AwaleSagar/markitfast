#!/usr/bin/env python3
"""Convert Indra Tiny ONNX models for RTen 0.24.0 compatibility.

RTen 0.24.0 does not support INT4/UINT4/FLOAT16 initializers or block-quantized
DequantizeLinear nodes. This script:
1. Precomputes block-quantized DequantizeLinear nodes (those with `block_size`)
   into FLOAT32 initializers and removes unused source initializers.
2. Widens remaining INT4/UINT4 initializers to INT8/UINT8 (exact same values)
   and FLOAT16 initializers / Cast-to-FLOAT16 nodes to FLOAT32.
3. Extracts `map.json` (the 973-element compact-class to vocabulary-id table)
   from `rec.onnx` so Rust can skip the final 1698-class Gather/ArgMax ops.
4. Copies `meta.json` and `table_verify.json` and writes `SHA256SUMS.txt`.

Usage:
    python3 convert_models.py \
        --source-dir tmp/ocr-ref/indra/indra_tiny \
        --output-dir crates/markitfast-ocr/weights
"""

from __future__ import annotations

import argparse
import collections
import hashlib
import json
import shutil
import struct
from math import prod
from pathlib import Path

import numpy as np

DEFAULT_SOURCE_REVISION = "3ad0f39b22b21028792139f257a80986b51ea51b"
MODELS = (
    "det.onnx",
    "order.onnx",
    "orient.onnx",
    "rec.onnx",
    "tsr_rel.onnx",
    "tsr_split.onnx",
)
DATA_FILES = (
    "meta.json",
    "table_verify.json",
)


def read_varint(buf: bytes, idx: int) -> tuple[int, int]:
    """Decode a protobuf base-128 varint starting at `idx`."""
    result = 0
    shift = 0
    while True:
        byte = buf[idx]
        idx += 1
        result |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return result, idx


def write_varint(value: int) -> bytes:
    """Encode a non-negative integer as a protobuf base-128 varint."""
    out = bytearray()
    while value > 0x7F:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def iter_fields(buf: bytes):
    """Yield `(field_number, wire_type, value)` tuples from a protobuf message."""
    idx = 0
    end = len(buf)
    while idx < end:
        key, idx = read_varint(buf, idx)
        field_num = key >> 3
        wire_type = key & 7
        if wire_type == 0:
            val, idx = read_varint(buf, idx)
        elif wire_type == 2:
            length, idx = read_varint(buf, idx)
            val = buf[idx : idx + length]
            idx += length
        elif wire_type == 5:
            val = buf[idx : idx + 4]
            idx += 4
        elif wire_type == 1:
            val = buf[idx : idx + 8]
            idx += 8
        else:
            raise ValueError(f"unsupported protobuf wire type: {wire_type}")
        yield field_num, wire_type, val


def emit_fields(fields) -> bytes:
    """Serialize `(field_number, wire_type, value)` tuples back to protobuf bytes."""
    parts = []
    for field_num, wire_type, val in fields:
        parts.append(write_varint((field_num << 3) | wire_type))
        if wire_type == 0:
            parts.append(write_varint(val))
        elif wire_type == 2:
            parts.append(write_varint(len(val)))
            parts.append(val)
        else:
            parts.append(val)
    return b"".join(parts)


def tensor_dims(fields: list[tuple[int, int, object]]) -> list[int]:
    """Extract `TensorProto.dims` (field 1, packed or repeated varint)."""
    dims: list[int] = []
    for field_num, wire_type, val in fields:
        if field_num == 1:
            if wire_type == 0:
                dims.append(int(val))
            else:
                idx = 0
                raw = bytes(val)
                while idx < len(raw):
                    dim, idx = read_varint(raw, idx)
                    dims.append(dim)
    return dims


def tensor_to_array(tensor_bytes: bytes) -> np.ndarray:
    """Decode an ONNX TensorProto (raw_data) into a NumPy array."""
    fields = list(iter_fields(tensor_bytes))
    data_type = next(v for f, _, v in fields if f == 2)
    raw = next(v for f, _, v in fields if f == 9)
    dims = tensor_dims(fields)
    count = prod(dims)
    if data_type in (21, 22):  # UINT4 (21) / INT4 (22)
        packed = np.frombuffer(raw, np.uint8)
        unpacked = np.stack([packed & 0x0F, packed >> 4], axis=1).ravel()[:count]
        arr = unpacked.astype(np.int32)
        if data_type == 22:
            arr = np.where(arr > 7, arr - 16, arr)
    else:
        dtype_map = {
            1: np.float32,
            2: np.uint8,
            3: np.int8,
            6: np.int32,
            7: np.int64,
            10: np.float16,
        }
        arr = np.frombuffer(raw, dtype_map[data_type])
    return arr.reshape(dims)


def widen_tensor(tensor_bytes: bytes, stats: collections.Counter) -> bytes:
    """Widen FLOAT16 -> FLOAT32 and UINT4/INT4 -> UINT8/INT8 in a TensorProto."""
    fields = list(iter_fields(tensor_bytes))
    data_type = next((v for f, _, v in fields if f == 2), 0)

    if data_type == 10:  # FLOAT16 -> FLOAT32
        raw_fields = [v for f, _, v in fields if f == 9]
        if len(raw_fields) != 1:
            raise ValueError("FLOAT16 tensor does not store raw_data")
        raw = raw_fields[0]
        count = len(raw) // 2
        values_f32 = struct.pack(f"<{count}f", *struct.unpack(f"<{count}e", raw))
        stats["float16"] += 1
        return emit_fields(
            [
                (f, w, 1 if f == 2 else values_f32 if f == 9 else v)
                for f, w, v in fields
            ]
        )

    if data_type not in (21, 22):
        return tensor_bytes

    count = prod(tensor_dims(fields))
    raw_fields = [v for f, _, v in fields if f == 9]
    if len(raw_fields) != 1:
        raise ValueError("INT4/UINT4 tensor does not store raw_data")
    out = bytearray()
    for byte in raw_fields[0]:
        for nibble in (byte & 0x0F, byte >> 4):
            if data_type == 22 and nibble > 7:
                out.append((nibble - 16) & 0xFF)
            else:
                out.append(nibble)
    if len(out) - count not in (0, 1):
        raise ValueError(f"unexpected packed 4-bit length: {len(out)} vs {count}")
    stats["int4" if data_type == 22 else "uint4"] += 1
    target_type = 3 if data_type == 22 else 2
    return emit_fields(
        [
            (f, w, target_type if f == 2 else bytes(out[:count]) if f == 9 else v)
            for f, w, v in fields
        ]
    )


def widen_attr(attr_bytes: bytes, stats: collections.Counter) -> bytes:
    """Widen embedded TensorProto attributes."""
    return emit_fields(
        [
            (f, w, widen_tensor(v, stats) if f == 5 and w == 2 else v)
            for f, w, v in iter_fields(attr_bytes)
        ]
    )


def widen_node(node_bytes: bytes, stats: collections.Counter) -> bytes:
    """Widen attributes and rewrite Cast-to-FLOAT16 nodes into Cast-to-FLOAT32."""
    fields = list(iter_fields(node_bytes))
    op_type = next((v for f, _, v in fields if f == 4), b"")
    if op_type == b"Cast":
        def rewrite_cast_attr(attr_bytes: bytes) -> bytes:
            return emit_fields(
                [
                    (f, w, 1 if f == 3 and v == 10 else v)
                    for f, w, v in iter_fields(attr_bytes)
                ]
            )

        rewritten = [
            (f, w, rewrite_cast_attr(v) if f == 5 else v) for f, w, v in fields
        ]
        encoded = emit_fields(rewritten)
        if encoded != node_bytes:
            stats["cast16"] += 1
        return encoded
    return emit_fields(
        [(f, w, widen_attr(v, stats) if f == 5 else v) for f, w, v in fields]
    )


def widen_graph(graph_bytes: bytes, stats: collections.Counter) -> bytes:
    """Widen all initializers and nodes in a GraphProto."""
    return emit_fields(
        [
            (
                f,
                w,
                widen_tensor(v, stats)
                if f == 5
                else widen_node(v, stats)
                if f == 1
                else v,
            )
            for f, w, v in iter_fields(graph_bytes)
        ]
    )


def fold_block_dequantize(graph_bytes: bytes, stats: collections.Counter) -> bytes:
    """Precompute block-quantized DequantizeLinear nodes into FLOAT32 initializers."""
    fields = list(iter_fields(graph_bytes))
    initializers: dict[bytes, bytes] = {
        next(v for f, _, v in iter_fields(v0) if f == 8): v0
        for f0, _, v0 in fields
        if f0 == 5
    }

    # Include constant tensors held inside Constant nodes.
    for f0, _, v0 in fields:
        if f0 == 1:
            nf = list(iter_fields(v0))
            if next((v for f, _, v in nf if f == 4), b"") == b"Constant":
                for f, _, v in nf:
                    if f == 5:
                        tensor_val = next(
                            (y for x, _, y in iter_fields(v) if x == 5), None
                        )
                        if tensor_val is not None:
                            out_name = next(y for x, _, y in nf if x == 2)
                            initializers[out_name] = tensor_val

    casts: dict[bytes, bytes] = {}
    for f0, _, v0 in fields:
        if f0 == 1:
            nf = list(iter_fields(v0))
            if next((v for f, _, v in nf if f == 4), b"") == b"Cast":
                casts[next(v for f, _, v in nf if f == 2)] = next(
                    v for f, _, v in nf if f == 1
                )

    def resolve_source(name: bytes) -> bytes:
        while name not in initializers:
            name = casts[name]
        return name

    kept = []
    added = []
    dropped: set[bytes] = set()
    for f0, w0, v0 in fields:
        if f0 == 1:
            nf = list(iter_fields(v0))
            op_type = next((v for f, _, v in nf if f == 4), b"")
            if op_type == b"DequantizeLinear":
                attrs: dict[bytes, int] = {}
                for f, _, v in nf:
                    if f == 5:
                        af = list(iter_fields(v))
                        attr_name = next(y for x, _, y in af if x == 1)
                        attr_int = next((y for x, _, y in af if x == 3), 0)
                        attrs[attr_name] = attr_int
                block_size = attrs.get(b"block_size", 0)
                if block_size:
                    inputs = [resolve_source(v) for f, _, v in nf if f == 1]
                    output_name = next(v for f, _, v in nf if f == 2)
                    quant = tensor_to_array(initializers[inputs[0]])
                    scale = tensor_to_array(initializers[inputs[1]])
                    zero_point = (
                        tensor_to_array(initializers[inputs[2]])
                        if len(inputs) > 2 and inputs[2]
                        else 0
                    )
                    axis = attrs.get(b"axis", 1)
                    if axis >> 63:
                        axis -= 1 << 64

                    def expand(arr: np.ndarray) -> np.ndarray:
                        return np.take(
                            np.repeat(arr, block_size, axis=axis),
                            range(quant.shape[axis]),
                            axis=axis,
                        )

                    if not isinstance(zero_point, int):
                        zero_point = expand(zero_point)
                    dequant = (
                        (quant - zero_point).astype(np.float32)
                        * expand(scale).astype(np.float32)
                    ).astype(scale.dtype).astype(np.float32)
                    tensor_proto = emit_fields(
                        [(1, 0, dim) for dim in dequant.shape]
                        + [(2, 0, 1), (8, 2, output_name), (9, 2, dequant.tobytes())]
                    )
                    added.append((5, 2, tensor_proto))
                    dropped.update(inputs)
                    stats["folded_dequant"] += 1
                    continue
        kept.append((f0, w0, v0))

    used = {
        v
        for f0, _, v0 in kept
        if f0 == 1
        for f, _, v in iter_fields(v0)
        if f == 1
    }
    kept = [
        entry
        for entry in kept
        if not (
            entry[0] == 5
            and (name := next(v for f, _, v in iter_fields(entry[2]) if f == 8))
            in dropped
            and name not in used
        )
    ]
    return emit_fields(kept + added)


def convert_model(src: Path, dst: Path) -> collections.Counter:
    """Convert a single ONNX model for RTen 0.24.0."""
    stats: collections.Counter = collections.Counter()
    raw = src.read_bytes()
    out = emit_fields(
        [
            (
                f,
                w,
                widen_graph(fold_block_dequantize(v, stats), stats)
                if f == 7
                else v,
            )
            for f, w, v in iter_fields(raw)
        ]
    )
    dst.write_bytes(out)
    return stats


def extract_rec_map(rec_onnx_path: Path) -> list[int]:
    """Extract the compact-class-to-vocab-id table from `rec.onnx`.

    The final Gather node in `rec.onnx` (`Gather ['_362', '_0'] -> ['logits']`)
    maps 973 active classes (plus 1 filler column at index 973) into the full
    1698-entry vocabulary. Inverting `_0` lets Rust argmax directly over `_35a`
    (973 scores per step) and map the winning index to the vocabulary id.
    """
    raw = rec_onnx_path.read_bytes()
    graph = next(v for f, _, v in iter_fields(raw) if f == 7)

    gather_index_name: bytes | None = None
    for f, _, v in iter_fields(graph):
        if f == 1:
            nf = list(iter_fields(v))
            op_type = next((y for x, _, y in nf if x == 4), b"")
            outputs = [y for x, _, y in nf if x == 2]
            if op_type == b"Gather" and outputs == [b"logits"]:
                inputs = [y for x, _, y in nf if x == 1]
                gather_index_name = inputs[1]
                break

    if gather_index_name is None:
        raise ValueError("could not find final Gather -> logits node in rec.onnx")

    for f, _, v in iter_fields(graph):
        if f == 5:
            tf = list(iter_fields(v))
            name = next((y for x, _, y in tf if x == 8), b"")
            if name == gather_index_name:
                indices = tensor_to_array(v).ravel()
                filler_index = int(indices.max())
                inverse: dict[int, int] = {}
                for vocab_id, compact_id in enumerate(indices):
                    cid = int(compact_id)
                    if cid < filler_index and cid not in inverse:
                        inverse[cid] = vocab_id
                if len(inverse) != filler_index:
                    raise ValueError(
                        f"expected {filler_index} compact classes, got {len(inverse)}"
                    )
                return [inverse[i] for i in range(filler_index)]

    raise ValueError(f"initializer {gather_index_name!r} not found in rec.onnx")


def sha256_file(path: Path) -> str:
    """Return lowercase hex SHA-256 digest of `path`."""
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Convert Indra Tiny ONNX weights for RTen 0.24.0."
    )
    parser.add_argument(
        "--source-dir",
        type=Path,
        required=True,
        help="Directory containing source Indra Tiny ONNX models and JSON metadata.",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        required=True,
        help="Destination directory for converted weights and SHA256SUMS.txt.",
    )
    parser.add_argument(
        "--source-revision",
        default=DEFAULT_SOURCE_REVISION,
        help="Upstream Indra Tiny commit/revision recorded in SHA256SUMS.txt.",
    )
    args = parser.parse_args()

    args.output_dir.mkdir(parents=True, exist_ok=True)
    written_files: list[Path] = []
    total_bytes = 0

    for name in MODELS:
        src = args.source_dir / name
        dst = args.output_dir / name
        stats = convert_model(src, dst)
        size = dst.stat().st_size
        total_bytes += size
        written_files.append(dst)
        print(f"{name}: {src.stat().st_size} -> {size} bytes {dict(stats)}")

    for name in DATA_FILES:
        src = args.source_dir / name
        dst = args.output_dir / name
        shutil.copy2(src, dst)
        size = dst.stat().st_size
        total_bytes += size
        written_files.append(dst)
        print(f"{name}: copied ({size} bytes)")

    rec_map = extract_rec_map(args.source_dir / "rec.onnx")
    map_path = args.output_dir / "map.json"
    map_path.write_text(json.dumps(rec_map) + "\n", encoding="utf-8")
    map_size = map_path.stat().st_size
    total_bytes += map_size
    written_files.append(map_path)
    print(f"map.json: extracted {len(rec_map)} entries ({map_size} bytes)")

    sums_lines = [
        f"# Source: Datalab Indra Tiny (Apache-2.0), revision {args.source_revision}",
        "# Generated by crates/markitfast-ocr/scripts/convert_models.py",
    ]
    for path in sorted(written_files, key=lambda p: p.name):
        sums_lines.append(f"{sha256_file(path)}  {path.name}")
    sums_path = args.output_dir / "SHA256SUMS.txt"
    sums_path.write_text("\n".join(sums_lines) + "\n", encoding="utf-8")

    print(
        f"Total embedded weight size: {total_bytes} bytes "
        f"({total_bytes / (1024 * 1024):.2f} MiB)"
    )


if __name__ == "__main__":
    main()
