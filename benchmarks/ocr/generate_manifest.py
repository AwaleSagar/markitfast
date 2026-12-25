#!/usr/bin/env python3
"""Generate benchmarks/ocr/manifest.json describing the 53-page synthetic/dev set."""

from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import struct
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import score  # noqa: E402


REPO_ROOT = Path(__file__).resolve().parents[2]


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _png_dimensions(path: Path) -> tuple[int, int]:
    """Read width and height directly from a PNG IHDR chunk (no Pillow required)."""
    with path.open("rb") as fh:
        header = fh.read(24)
    if len(header) < 24 or header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
        raise ValueError(f"Not a valid PNG file: {path}")
    width, height = struct.unpack(">II", header[16:24])
    return width, height


def build_manifest(img_dir: Path, truth_dir: Path, *, base_dir: Path) -> dict:
    """Build manifest dictionary for all PNG pages in ``img_dir``."""
    pngs = sorted(img_dir.glob("*.png"))
    if not pngs:
        raise FileNotFoundError(f"No PNG files found in {img_dir}")

    cat_counts: Counter[str] = Counter()
    total_words = 0
    total_numbers = 0
    total_chars = 0
    pages: list[dict] = []

    for img_path in pngs:
        page_id = img_path.stem
        category = page_id.split("__", 1)[0]
        is_blank = category.startswith("blank")
        truth_path = truth_dir / f"{page_id}.txt"
        with truth_path.open(encoding="utf-8", newline="") as fh:
            truth_raw = fh.read()
        truth_norm = score.normalize_for_scoring(truth_raw)
        tokens = truth_norm.split()
        n_words = 0 if is_blank else len(tokens)
        n_nums = 0 if is_blank else sum(1 for t in tokens if score.is_number_token(t))
        n_chars = 0 if is_blank else len(truth_norm)

        width, height = _png_dimensions(img_path)
        cat_counts[category] += 1
        total_words += n_words
        total_numbers += n_nums
        total_chars += n_chars

        pages.append(
            {
                "id": page_id,
                "category": category,
                "is_blank": is_blank,
                "is_two_column": "2col" in page_id,
                "image_relpath": img_path.resolve().relative_to(base_dir.resolve()).as_posix(),
                "truth_relpath": truth_path.resolve().relative_to(base_dir.resolve()).as_posix(),
                "image_sha256": _sha256(img_path),
                "truth_sha256": _sha256(truth_path),
                "image_bytes": img_path.stat().st_size,
                "width": width,
                "height": height,
                "truth_words": n_words,
                "truth_numbers": n_nums,
                "truth_chars": n_chars,
            }
        )

    return {
        "schema_version": 1,
        "dataset": "phase0_synthetic_dev_53",
        "total_pages": len(pages),
        "non_blank_pages": sum(1 for p in pages if not p["is_blank"]),
        "blank_pages": sum(1 for p in pages if p["is_blank"]),
        "categories": dict(sorted(cat_counts.items())),
        "totals": {
            "truth_words": total_words,
            "truth_numbers": total_numbers,
            "truth_chars": total_chars,
        },
        "pages": pages,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate OCR benchmark manifest JSON.")
    parser.add_argument(
        "--img-dir",
        type=Path,
        default=REPO_ROOT / "tmp" / "ocr-ref" / "pages" / "img",
        help="Directory containing benchmark PNG images.",
    )
    parser.add_argument(
        "--truth-dir",
        type=Path,
        default=REPO_ROOT / "tmp" / "ocr-ref" / "pages" / "truth",
        help="Directory containing ground-truth text files.",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=REPO_ROOT / "benchmarks" / "ocr" / "manifest.json",
        help="Destination path for manifest.json.",
    )
    args = parser.parse_args(argv)

    manifest = build_manifest(args.img_dir, args.truth_dir, base_dir=REPO_ROOT)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(
        f"Wrote {args.out}: {manifest['total_pages']} pages "
        f"({manifest['totals']['truth_words']} words, {manifest['totals']['truth_numbers']} numbers)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
