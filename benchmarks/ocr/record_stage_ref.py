#!/usr/bin/env python3
"""Record per-stage Python Indra Tiny outputs and OpenCV raster.rs references.

Populates ``benchmarks/ocr/.stage_ref/`` (git-ignored) so Phase 2 and Phase 3
Rust implementations have exact stage-by-stage ground truth:

1. ``indra_stages/``: per-page JSON for all 53 benchmark pages capturing
   orient/deskew, detect boxes & pictures, raw recognize lines/text/conf,
   tidied lines, reading order, layout blocks, table structures, and final
   Markdown.
2. ``raster/``: raw binary fixtures + ``manifest.json`` with exact OpenCV
   outputs for ``raster.rs`` (``INTER_AREA`` resize, ``INTER_LINEAR`` resize,
   ``warpAffine`` rotate with ``BORDER_REPLICATE`` and ``BORDER_CONSTANT``,
   4- and 8-connected components with stats, ``dilate``, Otsu threshold, and
   integral image).

Run with the reference venv (or let this script re-exec itself with
``--indra-python`` automatically when ``cv2`` / ``indra_ocr`` are absent).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time


REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_IMG_DIR = REPO_ROOT / "tmp" / "ocr-ref" / "pages" / "img"
DEFAULT_INDRA_PYTHON = REPO_ROOT / "tmp" / "ocr-ref" / "indra" / "venv" / "bin" / "python"
DEFAULT_INDRA_MODEL_DIR = REPO_ROOT / "tmp" / "ocr-ref" / "indra" / "indra_tiny"
DEFAULT_OUT_DIR = REPO_ROOT / "benchmarks" / "ocr" / ".stage_ref"


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _save_bin(path: Path, arr) -> dict:
    """Save a contiguous numpy array as raw little-endian bytes and return metadata."""
    import numpy as np

    contig = np.ascontiguousarray(arr)
    raw = contig.tobytes()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return {
        "file": path.name,
        "dtype": str(contig.dtype),
        "shape": list(contig.shape),
        "bytes": len(raw),
        "sha256": _sha256_bytes(raw),
    }


def _json_safe(obj):
    """Recursively convert numpy types/arrays into plain JSON-serializable Python types."""
    import numpy as np

    if isinstance(obj, np.ndarray):
        return obj.tolist()
    if isinstance(obj, (np.floating,)):
        return float(obj)
    if isinstance(obj, (np.integer,)):
        return int(obj)
    if isinstance(obj, (np.bool_,)):
        return bool(obj)
    if isinstance(obj, dict):
        return {str(k): _json_safe(v) for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [_json_safe(v) for v in obj]
    return obj


def record_raster_references(raster_dir: Path, sample_img: Path | None) -> dict:
    """Generate exact OpenCV reference inputs and outputs for ``raster.rs``."""
    import cv2
    import numpy as np

    raster_dir.mkdir(parents=True, exist_ok=True)
    cases: list[dict] = []

    # Deterministic synthetic grayscale images covering odd/even dimensions,
    # gradients, sharp edges, and text-like strokes.
    rng = np.random.default_rng(42)

    yy, xx = np.mgrid[0:65, 0:97]
    grad = ((xx * 2 + yy * 3) % 256).astype(np.uint8)

    checker = (((yy // 3) + (xx // 5)) % 2 * 220 + 20).astype(np.uint8)

    # Synthetic text-like canvas (white background, dark horizontal strokes)
    strokes = np.full((120, 200), 250, dtype=np.uint8)
    for row_y in (18, 42, 68, 95):
        strokes[row_y : row_y + 7, 15:85] = 25
        strokes[row_y : row_y + 7, 100:180] = 35
    noise = rng.integers(-8, 9, size=strokes.shape, dtype=np.int16)
    strokes = np.clip(strokes.astype(np.int16) + noise, 0, 255).astype(np.uint8)

    inputs: dict[str, np.ndarray] = {
        "grad_97x65": grad,
        "checker_97x65": checker,
        "strokes_200x120": strokes,
    }
    if sample_img is not None and sample_img.exists():
        img = cv2.imread(str(sample_img), cv2.IMREAD_GRAYSCALE)
        if img is not None:
            inputs["real_crop_256x192"] = np.ascontiguousarray(img[100:292, 100:356])

    input_meta = {name: _save_bin(raster_dir / f"in_{name}.bin", arr) for name, arr in inputs.items()}

    # 1. Resize (INTER_AREA and INTER_LINEAR)
    resize_specs = [
        ("grad_97x65", (48, 32), "area"),
        ("grad_97x65", (37, 29), "area"),
        ("grad_97x65", (150, 99), "linear"),
        ("checker_97x65", (33, 21), "area"),
        ("checker_97x65", (64, 48), "linear"),
        ("strokes_200x120", (96, 48), "area"),
        ("strokes_200x120", (312, 96), "linear"),
    ]
    if "real_crop_256x192" in inputs:
        resize_specs.extend(
            [
                ("real_crop_256x192", (128, 96), "area"),
                ("real_crop_256x192", (100, 75), "area"),
                ("real_crop_256x192", (320, 240), "linear"),
            ]
        )

    for idx, (in_name, (dst_w, dst_h), mode) in enumerate(resize_specs):
        interp = cv2.INTER_AREA if mode == "area" else cv2.INTER_LINEAR
        out = cv2.resize(inputs[in_name], (dst_w, dst_h), interpolation=interp)
        case_id = f"resize_{mode}_{idx:02d}_{in_name}_to_{dst_w}x{dst_h}"
        cases.append(
            {
                "id": case_id,
                "op": f"resize_{mode}",
                "input": in_name,
                "params": {"dst_w": dst_w, "dst_h": dst_h, "interpolation": mode},
                "output": _save_bin(raster_dir / f"out_{case_id}.bin", out),
            }
        )

    # 2. Rotate (getRotationMatrix2D + warpAffine)
    rotate_specs = [
        ("strokes_200x120", 1.5, "replicate"),
        ("strokes_200x120", -2.25, "replicate"),
        ("grad_97x65", 0.75, "replicate"),
        ("strokes_200x120", -1.8, "constant"),
    ]
    for idx, (in_name, degrees, border) in enumerate(rotate_specs):
        src = inputs[in_name]
        h, w = src.shape
        mat = cv2.getRotationMatrix2D((w / 2.0, h / 2.0), degrees, 1.0)
        bmode = cv2.BORDER_REPLICATE if border == "replicate" else cv2.BORDER_CONSTANT
        out = cv2.warpAffine(src, mat, (w, h), flags=cv2.INTER_LINEAR, borderMode=bmode)
        case_id = f"rotate_{idx:02d}_{in_name}_{border}"
        cases.append(
            {
                "id": case_id,
                "op": "rotate",
                "input": in_name,
                "params": {
                    "center": [w / 2.0, h / 2.0],
                    "degrees": degrees,
                    "border_mode": border,
                    "matrix": _json_safe(mat),
                },
                "output": _save_bin(raster_dir / f"out_{case_id}.bin", out),
            }
        )

    # 3. Binary masks for connected components and dilate
    mask_cc = np.zeros((40, 60), dtype=np.uint8)
    mask_cc[2:8, 3:12] = 1
    mask_cc[8:13, 12:18] = 1  # touches previous diagonally (8-conn merges, 4-conn separates)
    mask_cc[20:30, 5:25] = 1
    mask_cc[23:27, 10:20] = 0  # hole inside component
    mask_cc[15:18, 40:55] = 1
    mask_cc[35, 58] = 1  # single pixel at bottom-right
    input_meta["mask_cc_60x40"] = _save_bin(raster_dir / "in_mask_cc_60x40.bin", mask_cc)

    for conn in (4, 8):
        n_labels, labels, stats, _ = cv2.connectedComponentsWithStats(mask_cc, connectivity=conn)
        case_id = f"cc_conn{conn}_mask_cc_60x40"
        cases.append(
            {
                "id": case_id,
                "op": "connected_components",
                "input": "mask_cc_60x40",
                "params": {"connectivity": conn},
                "num_labels": int(n_labels),
                "stats": _json_safe(stats),  # [left, top, width, height, area] per label
                "labels": _save_bin(raster_dir / f"out_{case_id}_labels.bin", labels.astype(np.int32)),
            }
        )

    # 4. Dilate (rectangular structuring elements)
    dilate_specs = [
        ("mask_cc_60x40", (3, 3)),
        ("mask_cc_60x40", (1, 7)),
        ("mask_cc_60x40", (5, 1)),
    ]
    for idx, (in_name, (kw, kh)) in enumerate(dilate_specs):
        kernel = cv2.getStructuringElement(cv2.MORPH_RECT, (kw, kh))
        out = cv2.dilate(mask_cc, kernel)
        case_id = f"dilate_{idx:02d}_{in_name}_{kw}x{kh}"
        cases.append(
            {
                "id": case_id,
                "op": "dilate",
                "input": in_name,
                "params": {"kernel_w": kw, "kernel_h": kh},
                "output": _save_bin(raster_dir / f"out_{case_id}.bin", out),
            }
        )

    # 5. Otsu threshold + integral image (used in rot_gate / table_rel)
    thresh_val, otsu_out = cv2.threshold(
        strokes, 0, 1, cv2.THRESH_BINARY_INV + cv2.THRESH_OTSU
    )
    cases.append(
        {
            "id": "otsu_strokes_200x120",
            "op": "otsu_threshold_inv",
            "input": "strokes_200x120",
            "params": {"maxval": 1},
            "threshold": float(thresh_val),
            "output": _save_bin(raster_dir / "out_otsu_strokes_200x120.bin", otsu_out),
        }
    )

    ii = cv2.integral(otsu_out)
    cases.append(
        {
            "id": "integral_otsu_strokes_200x120",
            "op": "integral",
            "input": "otsu_strokes_200x120",
            "params": {},
            "output": _save_bin(raster_dir / "out_integral_otsu_strokes_200x120.bin", ii.astype(np.int32)),
        }
    )

    manifest = {
        "opencv_version": cv2.__version__,
        "inputs": input_meta,
        "cases": cases,
    }
    (raster_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


def record_indra_stages(
    img_dir: Path,
    model_dir: Path,
    stages_dir: Path,
    *,
    threads: int = 4,
    limit: int | None = None,
) -> dict:
    """Run Indra Tiny on all benchmark pages and record per-stage outputs."""
    os.environ["HF_HUB_OFFLINE"] = "1"
    import cv2
    import numpy as np
    import indra_ocr
    from indra_ocr import pipeline as pl

    stages_dir.mkdir(parents=True, exist_ok=True)
    conv = indra_ocr.load(
        str(model_dir),
        threads=threads,
        variant="tiny",
        mode="ocr",
        furniture=True,
    )
    ocr = conv.ocr

    pngs = sorted(img_dir.glob("*.png"))
    if limit is not None:
        pngs = pngs[:limit]

    index_entries: list[dict] = []

    for img_path in pngs:
        page_id = img_path.stem
        gray = cv2.imread(str(img_path), cv2.IMREAD_GRAYSCALE)
        if gray is None:
            raise RuntimeError(f"Failed to read {img_path}")
        orig_h, orig_w = gray.shape[:2]

        # Stage 1: orient / deskew (exact mirror of OrtOCR.__call__)
        t0 = time.perf_counter()
        small = pl.preview(gray)
        init_skew = float(pl.estimate_skew(small, pool=getattr(ocr, "pool", None)))
        orient_input_img = (
            pl.rotate_page(small, init_skew) if abs(init_skew) >= pl.DESKEW_MIN else small
        )
        probs = ocr.orientation_probs(orient_input_img)
        k = 0
        if probs is not None:
            k = int(probs.argmax())
            if probs[k] <= ocr.orient_min:
                sideways = float(
                    probs[1] + probs[3] + (probs[pl.VERTICAL] if len(probs) > pl.VERTICAL else 0.0)
                )
                k = ocr.read_turn(gray, init_skew, small, probs) if sideways >= pl.SIDEWAYS_MASS else 0
            elif k == 2:
                k = ocr.read_half_turn(gray, init_skew, small)
        orient_ms = (time.perf_counter() - t0) * 1e3

        t1 = time.perf_counter()
        gray_u, k, final_skew = ocr._turn(gray, k, init_skew, small)
        orient_ms += (time.perf_counter() - t1) * 1e3
        vertical = k == pl.VERTICAL

        # Stage 2: detect
        t2 = time.perf_counter()
        boxes, pictures = ocr.detect_all(gray_u)
        det_ms = (time.perf_counter() - t2) * 1e3

        # Stage 3: recognize (raw lines before assemble splitting)
        t3 = time.perf_counter()
        rec = ocr.recognize(gray_u, boxes, vertical=vertical)
        rec_ms = (time.perf_counter() - t3) * 1e3

        # Capture intermediate layout/order/tables by hooking table_blocks & reading_order
        captured: dict = {"order": None, "tables_raw": None, "tables_verified": None}
        orig_reading_order = ocr.reading_order
        orig_table_blocks = ocr.table_blocks

        def wrapped_reading_order(*args, **kwargs):
            order, layout, extra = orig_reading_order(*args, **kwargs)
            captured["order"] = [int(i) for i in order]
            return order, layout, extra

        def wrapped_table_blocks(*args, **kwargs):
            res = orig_table_blocks(*args, **kwargs)
            if isinstance(res, dict):
                captured["tables_raw"] = _json_safe({k: v for k, v in res.items() if k != "ms"})
            else:
                captured["tables_raw"] = _json_safe(res)
            return res

        ocr.reading_order = wrapped_reading_order
        ocr.table_blocks = wrapped_table_blocks
        try:
            timings = {"orient_ms": orient_ms, "det_ms": det_ms, "rec_ms": rec_ms}
            page = ocr.assemble(
                (gray_u.shape[1], gray_u.shape[0]),
                boxes,
                rec,
                timings,
                vertical=vertical,
                pictures=None if vertical else pictures,
                gray=gray_u,
            )
        finally:
            ocr.reading_order = orig_reading_order
            ocr.table_blocks = orig_table_blocks

        page.rotation = 0 if vertical else 90 * k
        page.skew = round(float(final_skew), 2)
        page.vertical = vertical
        if final_skew:
            wh = (gray_u.shape[1], gray_u.shape[0])
            for ln in page.lines:
                ln.box = pl.unrotate_box(ln.box, final_skew, wh)
            for b in page.blocks:
                b["bbox"] = pl.unrotate_box(b["bbox"], final_skew, wh)
        if vertical:
            W = gray_u.shape[0]
            for ln in page.lines:
                ln.box = [W - ln.box[3], ln.box[0], W - ln.box[1], ln.box[2]]
            for b in page.blocks:
                b["bbox"] = [W - b["bbox"][3], b["bbox"][0], W - b["bbox"][1], b["bbox"][2]]

        record = {
            "page_id": page_id,
            "image": {
                "filename": img_path.name,
                "width": orig_w,
                "height": orig_h,
                "sha256": _sha256_bytes(img_path.read_bytes()),
            },
            "orient": {
                "preview_shape": list(small.shape),
                "initial_skew_deg": round(init_skew, 4),
                "orient_probs": _json_safe(probs),
                "chosen_k": int(k),
                "final_rotation_deg": int(page.rotation),
                "final_skew_deg": float(page.skew),
                "vertical": bool(vertical),
                "upright_shape": list(gray_u.shape),
            },
            "detect": {
                "num_boxes": int(len(boxes)),
                "boxes": [[round(float(v), 2) for v in b[:4]] for b in boxes],
                "pictures": [[round(float(v), 2) for v in p[:4]] for p in pictures],
            },
            "recognize": {
                "num_lines": len(rec),
                "lines": [
                    {
                        "box": [round(float(v), 2) for v in b[:4]],
                        "text": text,
                        "conf": round(float(conf), 5),
                        "num_tokens": len(toks),
                    }
                    for b, (text, conf, toks) in zip(boxes, rec)
                ],
            },
            "layout": {
                "order": captured["order"],
                "blocks": _json_safe(page.blocks),
                "lines": [
                    {
                        "box": _json_safe(ln.box),
                        "text": ln.text,
                        "conf": round(float(ln.conf), 5),
                    }
                    for ln in page.lines
                ],
            },
            "tables": captured["tables_raw"],
            "markdown": page.markdown or "",
            "timings_ms": _json_safe(page.timings),
        }

        out_file = stages_dir / f"{page_id}.json"
        out_file.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
        index_entries.append(
            {
                "page_id": page_id,
                "file": out_file.name,
                "num_detect_boxes": record["detect"]["num_boxes"],
                "num_blocks": len(record["layout"]["blocks"]),
                "has_tables": bool(record["tables"]),
                "rotation_deg": record["orient"]["final_rotation_deg"],
                "skew_deg": record["orient"]["final_skew_deg"],
                "markdown_chars": len(record["markdown"]),
            }
        )

    index = {
        "indra_ocr_version": indra_ocr.__version__,
        "variant": "tiny",
        "mode": "ocr",
        "furniture": True,
        "threads": threads,
        "total_pages": len(index_entries),
        "pages": index_entries,
    }
    (stages_dir / "index.json").write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
    return index


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Record per-stage Python Indra Tiny & OpenCV raster.rs reference outputs."
    )
    parser.add_argument("--img-dir", type=Path, default=DEFAULT_IMG_DIR)
    parser.add_argument("--indra-python", type=Path, default=DEFAULT_INDRA_PYTHON)
    parser.add_argument("--indra-model-dir", type=Path, default=DEFAULT_INDRA_MODEL_DIR)
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--limit", type=int, default=None, help="Optional max pages to record.")
    parser.add_argument("--skip-indra", action="store_true", help="Only record OpenCV raster refs.")
    parser.add_argument("--skip-raster", action="store_true", help="Only record Indra stage refs.")
    args = parser.parse_args(argv)

    # Re-exec under the reference venv if cv2 or indra_ocr are not in the current interpreter.
    try:
        import cv2  # noqa: F401
        if not args.skip_indra:
            import indra_ocr  # noqa: F401
    except ImportError:
        if Path(sys.executable).resolve() != args.indra_python.resolve() and args.indra_python.exists():
            env = os.environ.copy()
            env["HF_HUB_OFFLINE"] = "1"
            return subprocess.call([str(args.indra_python), __file__, *(argv or sys.argv[1:])], env=env)
        raise

    args.out_dir.mkdir(parents=True, exist_ok=True)

    if not args.skip_raster:
        sample_img = args.img_dir / "clean__doc_test_1.png"
        raster_manifest = record_raster_references(args.out_dir / "raster", sample_img)
        print(
            f"Recorded {len(raster_manifest['cases'])} OpenCV raster.rs cases "
            f"(cv2 {raster_manifest['opencv_version']}) -> {args.out_dir / 'raster'}"
        )

    if not args.skip_indra:
        index = record_indra_stages(
            args.img_dir,
            args.indra_model_dir,
            args.out_dir / "indra_stages",
            threads=args.threads,
            limit=args.limit,
        )
        print(
            f"Recorded {index['total_pages']} Indra Tiny stage references "
            f"(indra_ocr {index['indra_ocr_version']}) -> {args.out_dir / 'indra_stages'}"
        )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
