#!/usr/bin/env python3
"""Stress the installed Python wheel on the normal fixture set in one process."""

import argparse
import hashlib
import json
import platform
import resource
import subprocess
import sys
import time
from pathlib import Path

from markitfast import MarkItDown

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures"


def current_rss():
    """Read live resident bytes, distinct from the process high-water mark."""
    import os

    if sys.platform.startswith("linux"):
        pages = int(Path("/proc/self/statm").read_text().split()[1])
        return pages * os.sysconf("SC_PAGE_SIZE")
    return 1024 * int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(os.getpid())]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--count", type=int, default=10_000)
    parser.add_argument("--interval", type=int, default=1_000)
    args = parser.parse_args()
    if min(args.count, args.interval) <= 0:
        parser.error("count and interval must be positive")
    manifest = json.loads((FIXTURES / "manifest.json").read_text())["fixtures"]
    paths = [item["path"] for item in manifest if item["kind"] == "normal"]
    if not paths or args.count < len(paths):
        parser.error("run at least one complete pass over the fixtures")
    converter = MarkItDown(pdf_backend="rust")

    def digest(path):
        result = converter.convert(FIXTURES / path)
        return result.title, hashlib.sha256(result.markdown.encode()).digest()

    # Warm up the parsers and remember the original results. Any exception
    # or panic aborts the run with a nonzero exit.
    expected = {path: digest(path) for path in paths}
    samples = {0: current_rss()}
    start = time.perf_counter()
    for index in range(args.count):
        path = paths[index % len(paths)]
        if digest(path) != expected[path]:
            raise RuntimeError(f"{path} changed output at iteration {index + 1}")
        if (index + 1) % args.interval == 0:
            samples[index + 1] = current_rss()
    elapsed = time.perf_counter() - start
    samples[args.count] = current_rss()
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    print(json.dumps({
        "platform": platform.platform(),
        "python": platform.python_version(),
        "fixtures": len(paths),
        "documents": args.count,
        "elapsed_seconds": round(elapsed, 4),
        "rss_bytes": samples,
        "rss_growth_bytes": samples[args.count] - samples[0],
        "peak_rss_bytes": peak if sys.platform == "darwin" else peak * 1024,
    }, indent=2))


if __name__ == "__main__":
    main()
