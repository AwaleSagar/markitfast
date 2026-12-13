#!/usr/bin/env python3
"""Record one machine's benchmark results in benchmarks/results/speed_summary.json.

For each format and tool it keeps the geometric mean of the per-file median times, in two
modes:

  - **Command line**: a fresh process per file (``cli_cold``).
  - **Python API**: one converter reused across calls (``py_warm``).

Usage (run after bench.py --compare):
    python3 benchmarks/speed_summary.py --id macos-arm64 \
        --label "macOS · Apple M5" \
        --cpu "Apple M5 (10 cores)" --ram "16 GB" \
        --baseline benchmarks/baseline_markitdown.json \
        --report benchmarks/latest_report.json

Only per-format times and machine details are stored, so the summary carries no local
paths. The script uses the standard library only.
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
from pathlib import Path
import sys
from typing import Any, Dict, List, Optional, Sequence, Tuple

BENCHMARKS_DIR = Path(__file__).resolve().parent
DEFAULT_SUMMARY = BENCHMARKS_DIR / "results" / "speed_summary.json"


def _valid_time(value: Any) -> bool:
    return type(value) in (float, int) and math.isfinite(value) and value > 0


def summarize_run(baseline: Dict[str, Any], report: Dict[str, Any]) -> Dict[str, Any]:
    """Pair each normal file with its reference and reject incomplete runs."""
    for key in ("platform", "machine", "cpu_count"):
        expected = baseline["environment"].get(key)
        if not expected or report["environment"].get(key) != expected:
            raise ValueError(f"Reference and comparison differ on {key}")

    normal = [item for item in baseline["items"] if item["kind"] == "normal"]
    references = {item["id"]: item for item in normal}
    if len(references) != len(normal):
        raise ValueError("Duplicate reference file ID")
    groups: Dict[str, Dict[str, List[Tuple[float, float]]]] = {}
    for mode, timing, items in (
        ("cli", "cli_cold", report.get("markitfast_cli", {})),
        ("py", "py_warm", (report.get("markitfast_py") or {}).get("items", {})),
    ):
        coverage = report["format_comparison"].get(mode, {})
        if not items and not coverage and not report.get(f"markitfast_{mode}"):
            continue
        # The baseline has no CLI timing for formats excluded by the offline CLI.
        expected_ids = {key for key, ref in references.items() if mode == "py" or ref.get(timing) is not None}
        if not expected_ids or set(items) != expected_ids:
            raise ValueError(f"{mode} file inventory differs from the reference")
        for key, item in items.items():
            ref = references[key]
            fmt = ref["format"]
            if ref["status"] != "ok" or item["status"] != "ok" or item["format"] != fmt:
                raise ValueError(f"Failed or mismatched {mode} conversion for {key}")
            ref_ms = (ref.get(timing) or {}).get("median_ms")
            mf_ms = (item.get(timing) or {}).get("median_ms")
            if not _valid_time(ref_ms) or not _valid_time(mf_ms):
                raise ValueError(f"Invalid {mode} timing for {key}")
            if item.get(f"ref_{timing}_ms") != ref_ms:
                raise ValueError(f"Wrong reference timing for {key} in {mode}")
            groups.setdefault(fmt, {"cli": [], "py": []})[mode].append((ref_ms, mf_ms))

    if not groups:
        raise ValueError("No paired timings in the comparison report")
    formats: Dict[str, Any] = {}
    for fmt, modes in sorted(groups.items()):
        row: Dict[str, Any] = {}
        for mode, pairs in modes.items():
            row[f"{mode}_files"] = len(pairs)
            for index, tool in enumerate(("markitdown", "markitfast")):
                values = [pair[index] for pair in pairs]
                row[f"{tool}_{mode}_ms"] = (
                    round(statistics.geometric_mean(values), 4) if values else None
                )
        formats[fmt] = row
    return formats


def cmd_summarize(args: argparse.Namespace) -> int:
    baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
    report = json.loads(args.report.read_text(encoding="utf-8"))
    env = report.get("environment", {})
    ref_env = baseline.get("environment", {})
    markitdown_version = (ref_env.get("tools", {}).get("markitdown", {}) or {}).get("version")

    entry = {
        "id": args.id,
        "label": args.label,
        "cpu": args.cpu,
        "ram": args.ram,
        "platform": env.get("platform"),
        "machine": env.get("machine"),
        "python": ref_env.get("python"),
        "markitdown": markitdown_version,
        "markitfast": args.markitfast,
        "captured_utc": env.get("captured_at_utc"),
        "markitdown_py_init_ms": baseline.get("markitdown_py_init_ms"),
        "markitdown_py_peak_rss_mb": baseline.get("markitdown_py_process_peak_rss_mb"),
        "markitfast_py_init_ms": (report.get("markitfast_py") or {}).get("init_ms"),
        "markitfast_py_peak_rss_mb": (report.get("markitfast_py") or {}).get("process_peak_rss_mb"),
        "formats": summarize_run(baseline, report),
    }

    summary: Dict[str, Any] = {"schema_version": 1, "machines": []}
    if args.out.exists():
        summary = json.loads(args.out.read_text(encoding="utf-8"))
    machines = [m for m in summary.get("machines", []) if m.get("id") != args.id]
    machines.append(entry)
    summary["description"] = (
        "Per-format times from benchmarks/bench.py, one entry per machine: for each tool, the "
        "geometric mean over a format's files of each file's median time. "
        "Written by benchmarks/speed_summary.py."
    )
    summary["machines"] = sorted(machines, key=lambda m: m["id"])
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"Recorded {args.id} in {args.out}")
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Record one machine's bench.py results in the speed summary.")
    parser.add_argument("--id", required=True, help="Stable machine id; reusing one replaces that entry.")
    parser.add_argument("--label", required=True, help="Short machine label.")
    parser.add_argument("--cpu", required=True, help="CPU description.")
    parser.add_argument("--ram", default=None, help="Installed memory, e.g. '16 GB'.")
    parser.add_argument("--markitfast", default="0.0.1", help="markitfast version or build measured.")
    parser.add_argument("--baseline", type=Path, required=True, help="baseline_markitdown.json from --capture-baseline.")
    parser.add_argument("--report", type=Path, required=True, help="latest_report.json from --compare.")
    parser.add_argument("--out", type=Path, default=DEFAULT_SUMMARY, help=f"Summary file (default: {DEFAULT_SUMMARY}).")
    try:
        return cmd_summarize(parser.parse_args(argv))
    except (OSError, KeyError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    sys.exit(main())
