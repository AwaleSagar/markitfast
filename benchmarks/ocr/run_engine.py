#!/usr/bin/env python3
"""Unified OCR engine benchmark runner.

Supports:
- ``tesseract``: invokes the system ``tesseract`` CLI via stdin/stdout.
- ``indra_tiny``: invokes Python ``indra_ocr`` (``variant='tiny'``,
  ``mode='ocr'``, ``furniture=True``, ``HF_HUB_OFFLINE=1``) using the
  reference venv (for Phase 1-3 baselines; never shipped).
- ``markitfast_builtin`` and ``markitfast_tesseract``: run
  ``markitfast --ocr=builtin`` or ``--ocr=tesseract`` on a one-page PDF of each
  page, so the times include process startup, PDF reading and image decoding.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time

try:
    import resource
except ImportError:  # Windows
    resource = None


REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_IMG_DIR = REPO_ROOT / "tmp" / "ocr-ref" / "pages" / "img"
DEFAULT_INDRA_PYTHON = REPO_ROOT / "tmp" / "ocr-ref" / "indra" / "venv" / "bin" / "python"
DEFAULT_INDRA_MODEL_DIR = REPO_ROOT / "tmp" / "ocr-ref" / "indra" / "indra_tiny"


_INDRA_WORKER_CODE = r"""
import json, os, resource, sys, time
os.environ["HF_HUB_OFFLINE"] = "1"

model_dir = sys.argv[1]
threads = int(sys.argv[2])
iters = int(sys.argv[3])
out_path = sys.argv[4]
imgs = sys.argv[5:]

t0 = time.perf_counter()
import indra_ocr
conv = indra_ocr.load(model_dir, threads=threads, variant="tiny", mode="ocr", furniture=True)
load_ms = (time.perf_counter() - t0) * 1e3

pages = []
for p in imgs:
    ms = []
    markup = ""
    err = None
    for _ in range(iters):
        a = time.perf_counter()
        try:
            (_, g), = conv.convert(p)
            if g.source == "error":
                raise RuntimeError(g.note)
            markup = g.markdown
            ms.append((time.perf_counter() - a) * 1e3)
        except Exception as exc:
            err = repr(exc)
    pages.append({
        "img": p,
        "page_id": os.path.splitext(os.path.basename(p))[0],
        "ms": ms,
        "markup": markup,
        "err": err,
    })

payload = {
    "engine": "indra_tiny",
    "threads": threads,
    "iters": iters,
    "load_ms": load_ms,
    "max_rss_bytes": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
    "pages": pages,
}
with open(out_path, "w", encoding="utf-8") as fh:
    json.dump(payload, fh)
"""


def _collect_images(img_dir: Path | None, images: list[Path] | None) -> list[Path]:
    if images:
        return [p.resolve() for p in images]
    if img_dir is None:
        raise ValueError("Either --img-dir or explicit image paths must be provided.")
    paths = sorted(img_dir.glob("*.png"))
    if not paths:
        raise FileNotFoundError(f"No .png images found in {img_dir}")
    return [p.resolve() for p in paths]


def run_tesseract(
    images: list[Path],
    *,
    iters: int,
    tesseract_bin: str,
    lang: str | None = None,
    psm: str | None = None,
) -> dict:
    """Run Tesseract CLI over ``images`` and return standardized result dict."""
    cmd = [tesseract_bin, "stdin", "stdout"]
    if lang:
        cmd += ["-l", lang]
    if psm:
        cmd += ["--psm", psm]

    pages = []
    for img_path in images:
        raw_bytes = img_path.read_bytes()
        ms: list[float] = []
        text = ""
        err = None
        for _ in range(iters):
            t0 = time.perf_counter()
            proc = subprocess.run(cmd, input=raw_bytes, capture_output=True)
            elapsed_ms = (time.perf_counter() - t0) * 1e3
            if proc.returncode != 0:
                err = proc.stderr.decode("utf-8", errors="replace").strip() or f"exit {proc.returncode}"
            else:
                text = proc.stdout.decode("utf-8", errors="replace")
                ms.append(elapsed_ms)
        pages.append(
            {
                "img": str(img_path),
                "page_id": img_path.stem,
                "ms": ms,
                "text": text,
                "err": err,
            }
        )

    return {
        "engine": "tesseract",
        "threads": 1,
        "iters": iters,
        "load_ms": 0.0,
        "max_rss_bytes": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
        "pages": pages,
    }


def run_indra_tiny(
    images: list[Path],
    *,
    threads: int,
    iters: int,
    indra_python: Path,
    model_dir: Path,
) -> dict:
    """Run Python Indra Tiny in an offline subprocess and return result dict."""
    env = os.environ.copy()
    env["HF_HUB_OFFLINE"] = "1"
    with tempfile.NamedTemporaryFile(suffix=".json", delete=False) as tmp:
        tmp_path = Path(tmp.name)
    try:
        cmd = [
            str(indra_python),
            "-c",
            _INDRA_WORKER_CODE,
            str(model_dir),
            str(threads),
            str(iters),
            str(tmp_path),
            *[str(p) for p in images],
        ]
        subprocess.run(cmd, env=env, check=True)
        return json.loads(tmp_path.read_text(encoding="utf-8"))
    finally:
        tmp_path.unlink(missing_ok=True)


def png_to_pdf(pngs: list[Path], out: Path) -> None:
    """Write a scanned PDF with one full-page image per 8-bit gray or RGB PNG."""
    objects: list[bytes] = [b"<< /Type /Catalog /Pages 2 0 R >>", b""]
    kids = []
    for png in pngs:
        data = png.read_bytes()
        width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", data[16:29])
        if depth != 8 or color not in (0, 2) or interlace:
            raise ValueError(f"{png}: only 8-bit gray or RGB PNGs without interlacing are supported")
        idat, pos = b"", 8
        while pos < len(data):
            (length,) = struct.unpack(">I", data[pos : pos + 4])
            if data[pos + 4 : pos + 8] == b"IDAT":
                idat += data[pos + 8 : pos + 8 + length]
            pos += 12 + length
        colors, space = (1, "DeviceGray") if color == 0 else (3, "DeviceRGB")
        number = len(objects) + 1
        kids.append(f"{number} 0 R")
        # PNG image data is a valid Flate stream with PNG predictors.
        image = (
            f"<< /Type /XObject /Subtype /Image /Width {width} /Height {height} "
            f"/ColorSpace /{space} /BitsPerComponent 8 /Filter /FlateDecode "
            f"/DecodeParms << /Predictor 15 /Colors {colors} /BitsPerComponent 8 "
            f"/Columns {width} >> /Length {len(idat)} >>\nstream\n"
        ).encode() + idat + b"\nendstream"
        draw = b"q 612 0 0 792 0 0 cm /Im Do Q"
        objects += [
            (
                f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {number + 1} 0 R "
                f"/Resources << /XObject << /Im {number + 2} 0 R >> >> >>"
            ).encode(),
            f"<< /Length {len(draw)} >>\nstream\n".encode() + draw + b"\nendstream",
            image,
        ]
    objects[1] = f"<< /Type /Pages /Kids [{' '.join(kids)}] /Count {len(kids)} >>".encode()
    pdf, offsets = b"%PDF-1.7\n", []
    for number, body in enumerate(objects, 1):
        offsets.append(len(pdf))
        pdf += f"{number} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(pdf)
    pdf += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    pdf += b"".join(f"{offset:010} 00000 n \n".encode() for offset in offsets)
    pdf += f"trailer << /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    out.write_bytes(pdf)


def run_markitfast(
    images: list[Path],
    *,
    backend: str,
    iters: int,
    markitfast_bin: Path,
    multipage: bool,
) -> dict:
    """Run ``markitfast --ocr=<backend>`` on ``images``, one PDF per page.

    With ``multipage``, also time one PDF that holds every page.
    """
    if not markitfast_bin.exists():
        raise FileNotFoundError(
            f"markitfast binary not found at {markitfast_bin}. "
            "Build it with `cargo build --release --features ocr-builtin`."
        )

    def convert(pdf: Path) -> tuple[list[float], str, str | None]:
        ms: list[float] = []
        markup, err = "", None
        for _ in range(iters):
            t0 = time.perf_counter()
            proc = subprocess.run([str(markitfast_bin), f"--ocr={backend}", str(pdf)], capture_output=True)
            elapsed_ms = (time.perf_counter() - t0) * 1e3
            if proc.returncode != 0:
                err = proc.stderr.decode("utf-8", errors="replace").strip() or f"exit {proc.returncode}"
            else:
                markup = proc.stdout.decode("utf-8", errors="replace")
                ms.append(elapsed_ms)
        return ms, markup, err

    pages = []
    result = {
        "engine": f"markitfast_{backend}",
        # Neither backend takes a thread count from the command line.
        "threads": None,
        "iters": iters,
        "load_ms": 0.0,
        "pages": pages,
    }
    with tempfile.TemporaryDirectory() as tmp:
        pdf = Path(tmp) / "scan.pdf"
        for img_path in images:
            png_to_pdf([img_path], pdf)
            ms, markup, err = convert(pdf)
            pages.append(
                {"img": str(img_path), "page_id": img_path.stem, "ms": ms, "markup": markup, "err": err}
            )
        if multipage:
            png_to_pdf(images, pdf)
            ms, _, err = convert(pdf)
            result["multipage"] = {"pages": len(images), "ms": ms, "err": err}
    if resource is not None:
        usage = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        # macOS reports bytes; Linux reports KiB.
        result["max_rss_bytes"] = usage if sys.platform == "darwin" else usage * 1024
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run an OCR engine on benchmark pages.")
    parser.add_argument(
        "--engine",
        choices=("tesseract", "indra_tiny", "markitfast_builtin", "markitfast_tesseract"),
        required=True,
        help="OCR engine to run.",
    )
    parser.add_argument(
        "--img-dir",
        type=Path,
        default=DEFAULT_IMG_DIR,
        help="Directory of .png pages (used if no positional image paths are given).",
    )
    parser.add_argument(
        "--out",
        type=Path,
        required=True,
        help="Output JSON path.",
    )
    parser.add_argument("--threads", type=int, default=4, help="Worker threads (default: 4).")
    parser.add_argument("--iters", type=int, default=1, help="Iterations per page (default: 1).")
    parser.add_argument(
        "--tesseract-bin",
        default="tesseract",
        help="Tesseract executable name or path.",
    )
    parser.add_argument("--lang", default=None, help="Optional Tesseract language (-l).")
    parser.add_argument("--psm", default=None, help="Optional Tesseract page segmentation mode.")
    parser.add_argument(
        "--indra-python",
        type=Path,
        default=DEFAULT_INDRA_PYTHON,
        help="Python interpreter with indra_ocr installed.",
    )
    parser.add_argument(
        "--indra-model-dir",
        type=Path,
        default=DEFAULT_INDRA_MODEL_DIR,
        help="Directory containing indra_tiny ONNX models.",
    )
    parser.add_argument(
        "--markitfast-bin",
        type=Path,
        default=REPO_ROOT / "target" / "release" / "markitfast",
        help="Path to markitfast binary built with --features ocr-builtin.",
    )
    parser.add_argument(
        "--multipage",
        action="store_true",
        help="Also time one PDF holding every page (markitfast engines).",
    )
    parser.add_argument(
        "images",
        nargs="*",
        type=Path,
        help="Optional explicit list of image paths.",
    )
    args = parser.parse_args(argv)

    images = _collect_images(args.img_dir, args.images)
    if args.engine == "tesseract":
        result = run_tesseract(
            images,
            iters=args.iters,
            tesseract_bin=args.tesseract_bin,
            lang=args.lang,
            psm=args.psm,
        )
    elif args.engine == "indra_tiny":
        result = run_indra_tiny(
            images,
            threads=args.threads,
            iters=args.iters,
            indra_python=args.indra_python,
            model_dir=args.indra_model_dir,
        )
    else:
        result = run_markitfast(
            images,
            backend=args.engine.removeprefix("markitfast_"),
            multipage=args.multipage,
            iters=args.iters,
            markitfast_bin=args.markitfast_bin,
        )

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    n_err = sum(1 for p in result["pages"] if p.get("err"))
    print(
        f"engine={result['engine']} pages={len(result['pages'])} "
        f"errors={n_err} load_ms={result['load_ms']:.1f} -> {args.out}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
