#!/usr/bin/env python3
"""Fetch and verify the open-licensed real-world benchmark corpus.

Downloads every item listed in ``benchmarks/corpus_manifest.json`` into an
external cache directory (default: ``/tmp/markitfast-corpus``), verifying exact
SHA-256 digests so third-party documents are never committed to git while
benchmarks remain 100% reproducible.

Usage:
    python benchmarks/fetch_corpus.py
    python benchmarks/fetch_corpus.py --dest /tmp/markitfast-corpus --formats pdf docx
    python benchmarks/fetch_corpus.py --verify-only
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = REPO_ROOT / "benchmarks" / "corpus_manifest.json"
DEFAULT_DEST = Path("/tmp/markitfast-corpus")
USER_AGENT = "markitfast-corpus-fetcher/0.1 (+https://github.com/markitfast)"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(65536):
            h.update(chunk)
    return h.hexdigest()


def download_file(url: str, dest: Path, timeout: int = 45) -> int:
    dest.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    tmp = dest.with_suffix(dest.suffix + ".part")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            with tmp.open("wb") as out:
                while chunk := resp.read(65536):
                    out.write(chunk)
        tmp.replace(dest)
        return dest.stat().st_size
    except Exception:
        if tmp.exists():
            tmp.unlink()
        raise


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Fetch and SHA-256 verify open-licensed real-world benchmark corpus."
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help=f"Path to corpus manifest JSON (default: {DEFAULT_MANIFEST}).",
    )
    parser.add_argument(
        "--dest",
        type=Path,
        default=DEFAULT_DEST,
        help=f"Target directory outside git repo (default: {DEFAULT_DEST}).",
    )
    parser.add_argument(
        "--formats",
        nargs="*",
        help="Optional subset of format names to fetch (e.g. pdf docx epub).",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Only verify already-downloaded files against SHA-256 checksums.",
    )
    parser.add_argument(
        "--update-hashes",
        action="store_true",
        help="Record observed SHA-256 and byte sizes back into the manifest (maintainer use).",
    )
    args = parser.parse_args(argv)

    manifest: Dict[str, Any] = json.loads(args.manifest.read_text(encoding="utf-8"))
    items: List[Dict[str, Any]] = manifest["items"]
    allowed_formats = {f.lower() for f in args.formats} if args.formats else None

    ok = 0
    failed = 0
    for item in items:
        if allowed_formats is not None and item["format"].lower() not in allowed_formats:
            continue

        rel_path = item["path"]
        target = args.dest / rel_path
        expected_sha = item.get("sha256")

        if target.exists() and expected_sha:
            actual_sha = sha256_file(target)
            if actual_sha == expected_sha:
                print(f"CACHED  {rel_path} ({target.stat().st_size} bytes)")
                ok += 1
                continue
            elif args.verify_only:
                print(
                    f"MISMATCH {rel_path}: expected {expected_sha}, got {actual_sha}",
                    file=sys.stderr,
                )
                failed += 1
                continue

        if args.verify_only:
            if not target.exists():
                print(f"MISSING {rel_path}", file=sys.stderr)
                failed += 1
            else:
                actual_sha = sha256_file(target)
                if expected_sha and actual_sha != expected_sha:
                    print(
                        f"MISMATCH {rel_path}: expected {expected_sha}, got {actual_sha}",
                        file=sys.stderr,
                    )
                    failed += 1
                else:
                    print(f"OK      {rel_path} ({target.stat().st_size} bytes)")
                    ok += 1
            continue

        try:
            size = download_file(item["url"], target)
            actual_sha = sha256_file(target)
            if args.update_hashes:
                item["sha256"] = actual_sha
                item["bytes"] = size
                print(f"LOCKED  {rel_path} ({size} bytes, sha256={actual_sha[:16]}...)")
                ok += 1
            elif expected_sha and actual_sha != expected_sha:
                print(
                    f"MISMATCH {rel_path}: expected {expected_sha}, got {actual_sha}",
                    file=sys.stderr,
                )
                failed += 1
            else:
                print(f"FETCHED {rel_path} ({size} bytes)")
                ok += 1
        except (urllib.error.URLError, OSError) as exc:
            print(f"ERROR   {rel_path}: {exc}", file=sys.stderr)
            failed += 1

    if args.update_hashes and failed == 0:
        args.manifest.write_text(
            json.dumps(manifest, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        print(f"Updated manifest hashes in {args.manifest}")

    print(f"Corpus summary: {ok} ok, {failed} failed (dest={args.dest})")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
