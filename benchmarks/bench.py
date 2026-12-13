#!/usr/bin/env python3
"""Reproducible golden-capture and benchmark harness for markitfast.

Compares ``markitfast`` (CLI and Python API) against pinned Microsoft
``markitdown`` v0.1.10 (and ``pandoc``, ``anydoc``, ``docling`` if installed)
under strictly equivalent startup and timing conditions:

  - **cli_cold**: fresh subprocess per conversion, measured with
    ``time.perf_counter_ns()`` and per-process peak RSS via ``/usr/bin/time``.
  - **py_warm**: single ``MarkItDown()`` instance amortized outside the timed
    loop (warm in-process), measured over repeated runs with ``perf_counter_ns``
    and the process peak working set on Windows or peak RSS on Unix.

Usage:
    # Capture Milestone 1 reference goldens & MarkItDown baseline:
    /tmp/markitfast-ref-venv/bin/python benchmarks/bench.py --capture-baseline

    # Compare markitfast (CLI and/or Python) against pinned MarkItDown:
    /tmp/markitfast-ref-venv/bin/python benchmarks/bench.py --compare \
        --markitfast-bin target/release/markitfast
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

BENCHMARKS_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCHMARKS_DIR.parent
FIXTURES_DIR = REPO_ROOT / "tests" / "fixtures"
GOLDEN_DIR = BENCHMARKS_DIR / "golden"
DEFAULT_CORPUS_DIR = Path("/tmp/markitfast-corpus")
DEFAULT_REF_VENV = Path(os.environ.get("MARKITFAST_REF_VENV", "/tmp/markitfast-ref-venv"))

sys.path.insert(0, str(BENCHMARKS_DIR))
import score as scorer  # noqa: E402

SPEED_TARGETS = {
    "docx": 20.0,
    "pptx": 20.0,
    "xlsx": 20.0,
}
DEFAULT_SPEED_TARGET = 10.0
QUALITY_TARGET_PCT = 95.0

# Formats requiring live external network calls in upstream CLI (skipped in offline CLI runs)
OFFLINE_CLI_SKIP_FORMATS = {"youtube", "audio", "wikipedia", "bing_serp"}


# ---------------------------------------------------------------------------
# System & tool probing
# ---------------------------------------------------------------------------


def _venv_executable(root: Path, name: str) -> Path:
    if os.name == "nt":
        return root / "Scripts" / f"{name}.exe"
    return root / "bin" / name


def _run_with_time(cmd: List[str], timeout: int = 120) -> Tuple[int, bytes, bytes, float, Optional[int]]:
    """Run subprocess wrapped with /usr/bin/time to capture exact per-process peak RSS.

    Returns (returncode, stdout_bytes, stderr_bytes, elapsed_ms, peak_rss_bytes).
    """
    time_bin = Path("/usr/bin/time")
    if time_bin.exists() and sys.platform == "darwin":
        wrapped = [str(time_bin), "-l", *cmd]
        mode = "darwin"
    elif time_bin.exists() and sys.platform.startswith("linux"):
        wrapped = [str(time_bin), "-v", *cmd]
        mode = "linux"
    else:
        wrapped = cmd
        mode = "none"

    t0 = time.perf_counter_ns()
    proc = subprocess.run(wrapped, capture_output=True, timeout=timeout)
    elapsed_ms = (time.perf_counter_ns() - t0) / 1_000_000.0

    stderr_text = proc.stderr.decode("utf-8", errors="replace")
    peak_rss: Optional[int] = None
    if mode == "darwin":
        m = re.search(r"^\s*(\d+)\s+maximum resident set size", stderr_text, re.MULTILINE)
        if m:
            peak_rss = int(m.group(1))
    elif mode == "linux":
        m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", stderr_text)
        if m:
            peak_rss = int(m.group(1)) * 1024

    return proc.returncode, proc.stdout, proc.stderr, elapsed_ms, peak_rss


def probe_tool(name: str, version_args: List[str]) -> Dict[str, Any]:
    path = shutil.which(name)
    if not path:
        return {"available": False, "path": None, "version": None}
    try:
        proc = subprocess.run([path, *version_args], capture_output=True, text=True, timeout=10)
        out = (proc.stdout or proc.stderr).strip().splitlines()
        ver = out[0] if out else "unknown"
        return {"available": True, "path": path, "version": ver}
    except Exception as exc:
        return {"available": False, "path": path, "version": f"error: {exc}"}


def probe_environment(ref_venv: Path, markitfast_bin: Optional[Path]) -> Dict[str, Any]:
    ref_py = _venv_executable(ref_venv, "python")
    ref_cli = _venv_executable(ref_venv, "markitdown")

    markitdown_ver = None
    if ref_py.exists():
        proc = subprocess.run(
            [str(ref_py), "-c", "import markitdown, sys; print(markitdown.__version__ + ' (Python ' + sys.version.split()[0] + ')')"],
            capture_output=True,
            text=True,
        )
        if proc.returncode == 0:
            markitdown_ver = proc.stdout.strip()

    mf_info: Dict[str, Any] = {"available": False, "path": None, "version": None}
    if markitfast_bin and markitfast_bin.exists():
        proc = subprocess.run([str(markitfast_bin), "--version"], capture_output=True, text=True)
        mf_info = {
            "available": proc.returncode == 0,
            "path": str(markitfast_bin),
            "version": proc.stdout.strip() if proc.returncode == 0 else None,
        }

    return {
        "captured_at_utc": datetime.now(timezone.utc).isoformat(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "python": sys.version.split()[0],
        "tools": {
            "markitdown": {
                "available": ref_cli.exists(),
                "path": str(ref_cli) if ref_cli.exists() else None,
                "version": markitdown_ver,
            },
            "markitfast_cli": mf_info,
            "pandoc": probe_tool("pandoc", ["--version"]),
            "anydoc": probe_tool("anydoc", ["--version"]),
            "docling": probe_tool("docling", ["--version"]),
            "exiftool": probe_tool("exiftool", ["-ver"]),
            "ffmpeg": probe_tool("ffmpeg", ["-version"]),
        },
    }


def summarize_timings(samples_ms: List[float], rss_samples: List[Optional[int]]) -> Dict[str, Any]:
    if not samples_ms:
        return {"runs": 0}
    ordered = sorted(samples_ms)
    p95_idx = min(len(ordered) - 1, max(0, int(round(0.95 * (len(ordered) - 1)))))
    valid_rss = [r for r in rss_samples if r is not None]
    return {
        "runs": len(samples_ms),
        "median_ms": round(statistics.median(ordered), 3),
        "mean_ms": round(statistics.mean(ordered), 3),
        "min_ms": round(ordered[0], 3),
        "p95_ms": round(ordered[p95_idx], 3),
        "peak_rss_mb": round(max(valid_rss) / (1024.0 * 1024.0), 2) if valid_rss else None,
    }


# ---------------------------------------------------------------------------
# Warm in-process Python runner (runs inside current interpreter or ref venv)
# ---------------------------------------------------------------------------


def _run_py_warm_worker(
    python_bin: Path,
    package_name: str,
    jobs: List[Dict[str, Any]],
    warm_runs: int,
) -> Dict[str, Any]:
    """Execute warm in-process benchmark in a clean Python subprocess so RSS is isolated."""
    worker_code = r"""
import hashlib, json, statistics, sys, time
from pathlib import Path

pkg = sys.argv[1]
warm_runs = int(sys.argv[2])
jobs = json.loads(sys.stdin.read())

if pkg == "markitdown":
    from markitdown import MarkItDown, StreamInfo
    import markitdown.converters._youtube_converter as yc
    import markitdown.converters._audio_converter as ac
    yc.IS_YOUTUBE_TRANSCRIPT_CAPABLE = False
    ac.transcribe_audio = lambda *a, **kw: ""
else:
    from markitfast import MarkItDown
    try:
        from markitfast import StreamInfo
    except ImportError:
        StreamInfo = None

t_init0 = time.perf_counter_ns()
md = MarkItDown()
init_ms = (time.perf_counter_ns() - t_init0) / 1_000_000.0

results = []
for job in jobs:
    path = job["abs_path"]
    url = job.get("url")
    kind = job.get("kind", "normal")
    size_bytes = Path(path).stat().st_size
    runs = 1 if kind in ("malformed", "limit") else (min(warm_runs, 3) if size_bytes > 500_000 else warm_runs)

    def invoke():
        if url and StreamInfo is not None:
            return md.convert(path, stream_info=StreamInfo(url=url))
        return md.convert(path)

    # Warmup (also captures output or error)
    err_type = None
    err_msg = None
    markdown = None
    title = None
    t_warm0 = time.perf_counter_ns()
    try:
        res = invoke()
        markdown = res.markdown
        title = getattr(res, "title", None)
    except Exception as exc:
        err_type = type(exc).__name__
        err_msg = str(exc)[:300]
    first_ms = (time.perf_counter_ns() - t_warm0) / 1_000_000.0

    samples = []
    if err_type is None:
        for _ in range(runs):
            t0 = time.perf_counter_ns()
            invoke()
            samples.append((time.perf_counter_ns() - t0) / 1_000_000.0)
    else:
        samples = [first_ms]

    ordered = sorted(samples)
    p95_idx = min(len(ordered) - 1, max(0, int(round(0.95 * (len(ordered) - 1)))))
    out_item = {
        "id": job["id"],
        "path": job["path"],
        "format": job["format"],
        "kind": kind,
        "bytes": size_bytes,
        "status": "ok" if err_type is None else "error",
        "error_type": err_type,
        "error_message": err_msg,
        "title": title,
        "markdown_chars": len(markdown) if markdown is not None else 0,
        "markdown_sha256": hashlib.sha256(markdown.encode("utf-8")).hexdigest() if markdown is not None else None,
        "py_warm": {
            "runs": len(samples),
            "median_ms": round(statistics.median(ordered), 3),
            "mean_ms": round(statistics.mean(ordered), 3),
            "min_ms": round(ordered[0], 3),
            "p95_ms": round(ordered[p95_idx], 3),
        },
    }
    if job.get("return_markdown") and markdown is not None:
        out_item["markdown"] = markdown
    results.append(out_item)

if sys.platform == "win32":
    # PeakWorkingSetSize is the high-water mark for this worker, in bytes.
    import ctypes
    from ctypes import wintypes

    class ProcessMemoryCounters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
            (field, ctypes.c_size_t) for field in (
                "PeakWorkingSetSize", "WorkingSetSize",
                "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
                "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage",
                "PagefileUsage", "PeakPagefileUsage",
            )
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    read_memory = kernel.K32GetProcessMemoryInfo
    read_memory.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessMemoryCounters), wintypes.DWORD]
    read_memory.restype = wintypes.BOOL
    counters = ProcessMemoryCounters()
    counters.cb = ctypes.sizeof(counters)
    if not read_memory(kernel.GetCurrentProcess(), ctypes.byref(counters), counters.cb):
        raise ctypes.WinError(ctypes.get_last_error())
    rss_bytes = counters.PeakWorkingSetSize
else:
    import resource
    usage = resource.getrusage(resource.RUSAGE_SELF)
    rss_bytes = int(usage.ru_maxrss) if sys.platform == "darwin" else int(usage.ru_maxrss) * 1024
print(json.dumps({
    "init_ms": round(init_ms, 3),
    "process_peak_rss_mb": round(rss_bytes / (1024.0 * 1024.0), 2),
    "items": results,
}))
"""
    proc = subprocess.run(
        [str(python_bin), "-c", worker_code, package_name, str(warm_runs)],
        input=json.dumps(jobs),
        capture_output=True,
        text=True,
        timeout=600,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Python warm worker ({package_name}) failed (rc={proc.returncode}):\n{proc.stderr}"
        )
    return json.loads(proc.stdout)


# ---------------------------------------------------------------------------
# Cold-start CLI benchmark helper
# ---------------------------------------------------------------------------


def benchmark_cli_cold(
    cli_bin: Path,
    jobs: List[Dict[str, Any]],
    cli_runs: int,
    *,
    extra_args: Optional[List[str]] = None,
    capture_output: bool = False,
) -> Dict[str, Dict[str, Any]]:
    """Benchmark fresh CLI invocations under identical cold-start timing."""
    out: Dict[str, Dict[str, Any]] = {}
    for job in jobs:
        job_id = job["id"]
        fmt = job["format"]
        kind = job.get("kind", "normal")
        if kind in ("malformed", "limit") or fmt in OFFLINE_CLI_SKIP_FORMATS:
            continue
        size_bytes = Path(job["abs_path"]).stat().st_size
        runs = 1 if size_bytes > 500_000 else cli_runs

        cmd = [str(cli_bin), *(extra_args or []), job["abs_path"]]
        samples_ms: List[float] = []
        rss_samples: List[Optional[int]] = []
        last_stdout = ""
        ok = True
        err_msg = None

        for _ in range(runs):
            rc, stdout_b, stderr_b, elapsed_ms, peak_rss = _run_with_time(cmd, timeout=120)
            if rc != 0:
                ok = False
                err_lines = [
                    ln.strip()
                    for ln in stderr_b.decode("utf-8", errors="replace").splitlines()
                    if ln.strip()
                    and not re.match(r"^\d+\.\d+\s+real\s+", ln.strip())
                    and "maximum resident set size" not in ln
                ]
                err_msg = " | ".join(err_lines[:2]) if err_lines else f"exit code {rc}"
                break
            samples_ms.append(elapsed_ms)
            rss_samples.append(peak_rss)
            if capture_output:
                try:
                    last_stdout = stdout_b.decode("utf-8")
                except UnicodeDecodeError as exc:
                    ok = False
                    err_msg = f"CLI output is not UTF-8: {exc}"
                    break

        entry: Dict[str, Any] = {
            "status": "ok" if ok else "error",
            "error": err_msg,
            "cli_cold": summarize_timings(samples_ms, rss_samples) if ok else None,
        }
        if capture_output and ok:
            entry["markdown"] = last_stdout
        out[job_id] = entry
    return out


# ---------------------------------------------------------------------------
# Dataset loaders
# ---------------------------------------------------------------------------


def load_fixture_jobs(return_markdown: bool = True) -> List[Dict[str, Any]]:
    manifest = json.loads((FIXTURES_DIR / "manifest.json").read_text(encoding="utf-8"))
    jobs: List[Dict[str, Any]] = []
    for rec in manifest["fixtures"]:
        abs_path = str((FIXTURES_DIR / rec["path"]).resolve())
        jobs.append(
            {
                "id": f"fixture:{rec['path']}",
                "dataset": "fixtures",
                "path": rec["path"],
                "abs_path": abs_path,
                "format": rec["format"],
                "kind": rec["kind"],
                "url": rec.get("url"),
                "expected_error": rec.get("expected_error"),
                "return_markdown": return_markdown,
            }
        )
    return jobs


def load_corpus_jobs(corpus_dir: Path, return_markdown: bool = False) -> List[Dict[str, Any]]:
    manifest_path = BENCHMARKS_DIR / "corpus_manifest.json"
    if not manifest_path.exists() or not corpus_dir.exists():
        return []
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    jobs: List[Dict[str, Any]] = []
    for item in manifest["items"]:
        target = corpus_dir / item["path"]
        if not target.exists():
            continue
        jobs.append(
            {
                "id": f"corpus:{item['id']}",
                "dataset": "corpus",
                "path": item["path"],
                "abs_path": str(target.resolve()),
                "format": item["format"],
                "kind": "normal",
                "url": item.get("url_hint"),
                "license": item.get("license"),
                "return_markdown": return_markdown,
            }
        )
    return jobs


def golden_path_for_fixture(rel_path: str) -> Path:
    return GOLDEN_DIR / "fixtures" / f"{rel_path}.md"


# ---------------------------------------------------------------------------
# Baseline capture mode
# ---------------------------------------------------------------------------


def capture_baseline(args: argparse.Namespace) -> int:
    ref_venv: Path = args.ref_venv
    ref_py = _venv_executable(ref_venv, "python")
    ref_cli = _venv_executable(ref_venv, "markitdown")
    if not ref_py.exists() or not ref_cli.exists():
        print(
            f"ERROR: reference venv not found at {ref_venv}. Run ./benchmarks/setup_reference.sh first.",
            file=sys.stderr,
        )
        return 1

    env_info = probe_environment(ref_venv, args.markitfast_bin)
    fixture_jobs = load_fixture_jobs(return_markdown=True)
    corpus_jobs = load_corpus_jobs(args.corpus_dir, return_markdown=False)
    all_jobs = fixture_jobs + corpus_jobs

    print(
        f"Capturing pinned MarkItDown baseline on {len(fixture_jobs)} fixtures + {len(corpus_jobs)} corpus files..."
    )

    # 1. Warm in-process Python benchmark + golden capture
    py_data = _run_py_warm_worker(ref_py, "markitdown", all_jobs, warm_runs=args.warm_runs)

    # 2. Cold-start CLI benchmark (normal/empty/edge fixtures + corpus)
    cli_jobs = [j for j in all_jobs if j.get("kind") == "normal" and j["format"] not in OFFLINE_CLI_SKIP_FORMATS]
    print(f"Running cold-start CLI benchmark on {len(cli_jobs)} files (runs={args.cli_runs})...")
    cli_data = benchmark_cli_cold(ref_cli, cli_jobs, cli_runs=args.cli_runs)

    # 3. Save synthetic fixture goldens & compute PDF ground-truth scores
    gt_path = BENCHMARKS_DIR / "pdf_table_ground_truth.json"
    pdf_gt = json.loads(gt_path.read_text(encoding="utf-8")) if gt_path.exists() else {}

    golden_meta: Dict[str, Any] = {
        "reference_package": env_info["tools"]["markitdown"]["version"],
        "fixtures": {},
    }

    job_by_id = {j["id"]: j for j in all_jobs}
    combined_items: List[Dict[str, Any]] = []
    per_format_py: Dict[str, List[float]] = {}
    per_format_cli: Dict[str, List[float]] = {}
    per_format_rss: Dict[str, List[float]] = {}

    for item in py_data["items"]:
        jid = item["id"]
        job = job_by_id[jid]
        md_text = item.pop("markdown", None)
        cli_entry = cli_data.get(jid)

        record: Dict[str, Any] = {
            **item,
            "dataset": job["dataset"],
            "cli_cold": cli_entry["cli_cold"] if cli_entry and cli_entry["status"] == "ok" else None,
        }

        if job["dataset"] == "fixtures":
            rel = job["path"]
            gpath = golden_path_for_fixture(rel)
            if md_text is not None:
                gpath.parent.mkdir(parents=True, exist_ok=True)
                gpath.write_bytes(md_text.encode("utf-8"))
            golden_meta["fixtures"][rel] = {
                "format": item["format"],
                "kind": item["kind"],
                "status": item["status"],
                "title": item["title"],
                "markdown_chars": item["markdown_chars"],
                "markdown_sha256": item["markdown_sha256"],
                "error_type": item["error_type"],
                "golden_file": str(gpath.relative_to(REPO_ROOT)) if md_text is not None else None,
            }
            if rel in pdf_gt and md_text is not None:
                gt_score = scorer.score_pdf_ground_truth(md_text, pdf_gt[rel])
                record["pdf_ground_truth"] = gt_score
                golden_meta["fixtures"][rel]["pdf_ground_truth"] = gt_score

        if item["kind"] == "normal" and item["status"] == "ok":
            fmt = item["format"]
            per_format_py.setdefault(fmt, []).append(item["py_warm"]["median_ms"])
            if record["cli_cold"]:
                per_format_cli.setdefault(fmt, []).append(record["cli_cold"]["median_ms"])
                if record["cli_cold"].get("peak_rss_mb") is not None:
                    per_format_rss.setdefault(fmt, []).append(record["cli_cold"]["peak_rss_mb"])

        combined_items.append(record)

    # Aggregate per-format summary
    format_summary: Dict[str, Any] = {}
    for fmt in sorted(set(per_format_py) | set(per_format_cli)):
        py_vals = per_format_py.get(fmt, [])
        cli_vals = per_format_cli.get(fmt, [])
        rss_vals = per_format_rss.get(fmt, [])
        format_summary[fmt] = {
            "files_measured": len(py_vals),
            "py_warm_median_ms": round(statistics.median(py_vals), 3) if py_vals else None,
            "py_warm_mean_ms": round(statistics.mean(py_vals), 3) if py_vals else None,
            "cli_cold_median_ms": round(statistics.median(cli_vals), 3) if cli_vals else None,
            "cli_peak_rss_mb": round(max(rss_vals), 2) if rss_vals else None,
            "speedup_target": SPEED_TARGETS.get(fmt, DEFAULT_SPEED_TARGET),
        }

    GOLDEN_DIR.mkdir(parents=True, exist_ok=True)
    (GOLDEN_DIR / "metadata.json").write_text(
        json.dumps(golden_meta, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )

    baseline = {
        "schema_version": 1,
        "environment": env_info,
        "markitdown_py_init_ms": py_data["init_ms"],
        "markitdown_py_process_peak_rss_mb": py_data["process_peak_rss_mb"],
        "format_summary": format_summary,
        "items": combined_items,
    }
    baseline_path = BENCHMARKS_DIR / "baseline_markitdown.json"
    baseline_path.write_text(
        json.dumps(baseline, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    write_markdown_report(baseline, comparison=None, out_path=BENCHMARKS_DIR / "REPORT.md")
    print(f"Saved golden outputs under {GOLDEN_DIR} and baseline to {baseline_path}")
    return 0


# ---------------------------------------------------------------------------
# Comparison mode (markitfast vs pinned MarkItDown + optional competitors)
# ---------------------------------------------------------------------------


def summarize_mode(
    jobs: List[Dict[str, Any]], results: Dict[str, Dict[str, Any]], mode: str
) -> Dict[str, Dict[str, Any]]:
    """Keep cold CLI and warm Python populations, timings and quality independent."""
    timing_key = {"cli": "cli_cold", "py": "py_warm"}[mode]
    groups: Dict[str, List[Dict[str, Any]]] = {}
    for job in jobs:
        groups.setdefault(job["format"], []).append(job)

    summary = {}
    for fmt, group in sorted(groups.items()):
        successful = [
            results[job["id"]] for job in group
            if results.get(job["id"], {}).get("status") == "ok"
        ]
        timings = [item[timing_key] for item in successful if item.get(timing_key)]
        times = [t["median_ms"] for t in timings if t.get("median_ms") is not None]
        rss = [t["peak_rss_mb"] for t in timings if t.get("peak_rss_mb") is not None]
        speeds = [
            item[f"{mode}_speedup"] for item in successful
            if item.get(f"{mode}_speedup") is not None
        ]
        # The corpus has timings but no redistributed reference Markdown.
        fixtures = [job["id"] for job in group if job["dataset"] == "fixtures"]
        scores = [
            results[jid]["quality"]["composite_pct"] for jid in fixtures
            if results.get(jid, {}).get("status") == "ok" and results[jid].get("quality")
        ]
        target = SPEED_TARGETS.get(fmt, DEFAULT_SPEED_TARGET)
        speed = statistics.median(speeds) if speeds else None
        quality = statistics.mean(scores) if scores else None
        complete = len(successful) == len(group)
        quality_pass = (
            complete and len(scores) == len(fixtures)
            and quality is not None and quality >= QUALITY_TARGET_PCT
        )
        speed_pass = (
            complete and len(speeds) == len(times) == len(group)
            and speed is not None and speed >= target
        )
        summary[fmt] = {
            "files_ok": len(successful),
            "files_total": len(group),
            "exact_markdown": sum(item.get("markdown_exact") is True for item in successful),
            "median_ms": round(statistics.median(times), 3) if times else None,
            "peak_rss_mb": max(rss) if rss else None,
            "speedup_vs_markitdown": round(speed, 2) if speed is not None else None,
            "speed_files": len(speeds),
            "speed_target": target,
            "speed_pass": speed_pass,
            "fixtures_scored": len(scores),
            "fixtures_total": len(fixtures),
            "quality_pct": round(quality, 2) if quality is not None else None,
            "quality_pass": quality_pass,
            "status": "PASS" if speed_pass and quality_pass else "FAIL",
        }
    return summary


def load_goldens(jobs: List[Dict[str, Any]], references: Dict[str, Any]) -> Dict[str, str]:
    """Verify every normal fixture before timing, even if the candidate fails."""
    expected = {
        jid for jid, ref in references.items()
        if ref["dataset"] == "fixtures" and ref["kind"] == "normal"
    }
    selected = [job["id"] for job in jobs if job["dataset"] == "fixtures"]
    if not expected or len(selected) != len(expected) or set(selected) != expected:
        raise ValueError("normal fixture IDs differ from the baseline")
    goldens = {}
    for job in jobs:
        if job["dataset"] != "fixtures":
            continue
        jid = job["id"]
        data = golden_path_for_fixture(job["path"]).read_bytes()
        if hashlib.sha256(data).hexdigest() != references.get(jid, {}).get("markdown_sha256"):
            raise ValueError(f"golden Markdown differs from the baseline for {jid}")
        goldens[jid] = data.decode("utf-8")
    return goldens


def run_comparison(args: argparse.Namespace) -> int:
    baseline_path = BENCHMARKS_DIR / "baseline_markitdown.json"
    if not baseline_path.exists():
        print("ERROR: baseline_markitdown.json missing. Run --capture-baseline first.", file=sys.stderr)
        return 1

    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    if not (args.markitfast_bin or args.markitfast_python):
        print("ERROR: no markitfast CLI or Python interpreter selected.", file=sys.stderr)
        return 1
    for executable in (args.markitfast_bin, args.markitfast_python):
        if executable is not None and not executable.is_file():
            print(f"ERROR: executable missing: {executable}", file=sys.stderr)
            return 1
    env_info = probe_environment(args.ref_venv, args.markitfast_bin)

    fixture_jobs = load_fixture_jobs(return_markdown=True)
    corpus_jobs = load_corpus_jobs(args.corpus_dir, return_markdown=False)
    normal_jobs = [j for j in (fixture_jobs + corpus_jobs) if j.get("kind") == "normal"]

    gt_path = BENCHMARKS_DIR / "pdf_table_ground_truth.json"
    pdf_gt = json.loads(gt_path.read_text(encoding="utf-8")) if gt_path.exists() else {}
    ref_by_id = {item["id"]: item for item in baseline["items"]}

    try:
        goldens = load_goldens(normal_jobs, ref_by_id)
    except (OSError, ValueError) as exc:
        print(f"ERROR: cannot verify golden Markdown: {exc}", file=sys.stderr)
        return 1

    comparison: Dict[str, Any] = {
        "schema_version": 2,
        "environment": env_info,
        "markitfast_cli": {},
        "markitfast_py": {},
        "competitors_cli": {},
        "format_comparison": {},
    }

    # 1. Benchmark markitfast CLI (cold start, matched conditions)
    if args.markitfast_bin:
        cli_jobs = [j for j in normal_jobs if j["format"] not in OFFLINE_CLI_SKIP_FORMATS]
        print(f"Benchmarking markitfast CLI ({args.markitfast_bin}) on {len(cli_jobs)} files...")
        mf_cli = benchmark_cli_cold(
            args.markitfast_bin, cli_jobs, cli_runs=args.cli_runs, capture_output=True
        )
        for job in cli_jobs:
            jid = job["id"]
            entry = mf_cli.get(jid)
            if not entry:
                continue
            md_out = entry.pop("markdown", None)
            ref_item = ref_by_id.get(jid, {})
            ref_cli_ms = (ref_item.get("cli_cold") or {}).get("median_ms")
            mf_ms = (entry.get("cli_cold") or {}).get("median_ms")

            rec: Dict[str, Any] = {
                "format": job["format"],
                "dataset": job["dataset"],
                "path": job["path"],
                "status": entry["status"],
                "error": entry["error"],
                "markdown_exact": (
                    hashlib.sha256(md_out.encode("utf-8")).hexdigest() == ref_item["markdown_sha256"]
                    if md_out is not None and ref_item.get("markdown_sha256") else None
                ),
                "cli_cold": entry["cli_cold"],
                "ref_cli_cold_ms": ref_cli_ms,
                "cli_speedup": ref_cli_ms / mf_ms if (ref_cli_ms and mf_ms and mf_ms > 0) else None,
            }
            if md_out is not None and job["dataset"] == "fixtures":
                rec["quality"] = scorer.score_markdown(goldens[jid], md_out)
                if job["path"] in pdf_gt:
                    rec["pdf_ground_truth"] = scorer.score_pdf_ground_truth(md_out, pdf_gt[job["path"]])
            comparison["markitfast_cli"][jid] = rec

    # 1b. Benchmark installed optional competitors under identical cold-start CLI conditions
    competitor_specs = {
        "pandoc": (["-t", "gfm"], {"docx", "epub", "html", "ipynb", "csv"}),
        "anydoc": ([], {"docx", "pptx", "xlsx", "xls", "html", "pdf", "epub"}),
        "docling": ([], {"pdf", "docx", "pptx", "xlsx", "html"}),
    }
    for comp_name, (comp_args, comp_formats) in competitor_specs.items():
        tool_info = env_info["tools"].get(comp_name, {})
        if not tool_info.get("available") or not tool_info.get("path"):
            comparison["competitors_cli"][comp_name] = {"available": False}
            continue
        comp_jobs = [j for j in normal_jobs if j["format"] in comp_formats]
        if comp_jobs:
            print(f"Benchmarking competitor {comp_name} on {len(comp_jobs)} files...")
            comparison["competitors_cli"][comp_name] = {
                "available": True,
                "version": tool_info["version"],
                "items": benchmark_cli_cold(
                    Path(tool_info["path"]), comp_jobs, cli_runs=args.cli_runs, extra_args=comp_args
                ),
            }

    # 2. Benchmark markitfast Python API (warm in-process, if interpreter provided)
    if args.markitfast_python:
        print(f"Benchmarking markitfast Python ({args.markitfast_python}) on {len(normal_jobs)} files...")
        py_out = _run_py_warm_worker(
            args.markitfast_python, "markitfast", normal_jobs, warm_runs=args.warm_runs
        )
        comparison["markitfast_py"]["init_ms"] = py_out["init_ms"]
        comparison["markitfast_py"]["process_peak_rss_mb"] = py_out["process_peak_rss_mb"]
        items_map: Dict[str, Any] = {}
        for item in py_out["items"]:
            jid = item["id"]
            md_out = item.pop("markdown", None)
            ref_item = ref_by_id.get(jid, {})
            ref_py_ms = (ref_item.get("py_warm") or {}).get("median_ms")
            mf_py_ms = (item.get("py_warm") or {}).get("median_ms")
            item["markdown_exact"] = (
                item["markdown_sha256"] == ref_item["markdown_sha256"]
                if item["status"] == "ok" and ref_item.get("markdown_sha256") else None
            )
            item["ref_py_warm_ms"] = ref_py_ms
            item["py_speedup"] = (
                ref_py_ms / mf_py_ms
                if item["status"] == "ok" and ref_py_ms and mf_py_ms and mf_py_ms > 0
                else None
            )
            if md_out is not None and jid.startswith("fixture:"):
                rel = jid.removeprefix("fixture:")
                item["quality"] = scorer.score_markdown(goldens[jid], md_out)
                if rel in pdf_gt:
                    item["pdf_ground_truth"] = scorer.score_pdf_ground_truth(md_out, pdf_gt[rel])
            items_map[jid] = item
        comparison["markitfast_py"]["items"] = items_map

    if args.markitfast_bin:
        comparison["format_comparison"]["cli"] = summarize_mode(
            cli_jobs, comparison["markitfast_cli"], "cli"
        )
    if args.markitfast_python:
        comparison["format_comparison"]["py"] = summarize_mode(normal_jobs, items_map, "py")

    out_json = BENCHMARKS_DIR / "latest_report.json"
    out_json.write_text(json.dumps(comparison, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    write_markdown_report(baseline, comparison=comparison, out_path=BENCHMARKS_DIR / "REPORT.md")
    print(f"Wrote comparison report to {out_json} and {BENCHMARKS_DIR / 'REPORT.md'}")
    return 0


# ---------------------------------------------------------------------------
# Markdown report renderer
# ---------------------------------------------------------------------------


def write_markdown_report(
    baseline: Dict[str, Any],
    comparison: Optional[Dict[str, Any]],
    out_path: Path,
) -> None:
    env = (comparison or baseline)["environment"]
    tools = env["tools"]
    lines = [
        "# markitfast Benchmark Report",
        "",
        f"- **Captured (UTC):** `{env['captured_at_utc']}`",
        f"- **Platform:** `{env['platform']}` (`{env['machine']}`, {env['cpu_count']} CPUs)",
        f"- **Pinned Reference:** `markitdown {baseline['environment']['tools']['markitdown']['version']}`",
        f"- **markitfast CLI:** `{tools['markitfast_cli']['version'] or 'not benchmarked'}`",
        f"- **Competitors:** pandoc=`{tools['pandoc']['version'] or 'unavailable'}`, "
        f"anydoc=`{tools['anydoc']['version'] or 'unavailable'}`, "
        f"docling=`{tools['docling']['version'] or 'unavailable'}`",
        f"- **Optional system tools:** exiftool=`{tools['exiftool']['version'] or 'unavailable'}`, "
        f"ffmpeg=`{tools['ffmpeg']['version'] or 'unavailable'}`",
        "",
        "## Methodology",
        "",
        "- **Cold-start CLI (`cli_cold`):** fresh subprocess per conversion, measured with",
        "  `time.perf_counter_ns()`. Peak RSS uses `/usr/bin/time` where available.",
        "- **Warm in-process Python (`py_warm`):** single `MarkItDown()` initialized once",
        f"  (MarkItDown init: **{baseline['markitdown_py_init_ms']:.1f} ms**, process peak RSS:",
        f"  **{baseline['markitdown_py_process_peak_rss_mb']:.1f} MiB**), 1 warmup + repeated timed calls.",
        "- **Quality:** composite 0–100% score (`benchmarks/score.py`) across normalized text,",
        "  headings, GFM tables, lists, links, and code blocks, plus ground-truth PDF table",
        "  cell F1 and multi-column reading order.",
        "",
        "## Pinned MarkItDown v0.1.10 Baseline by Format",
        "",
        "| Format | Files | Warm Python Median (ms) | Cold CLI Median (ms) | CLI Peak RSS (MiB) | Speedup Target |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for fmt, stats in sorted(baseline["format_summary"].items()):
        py_ms = f"{stats['py_warm_median_ms']:.2f}" if stats["py_warm_median_ms"] is not None else "—"
        cli_ms = f"{stats['cli_cold_median_ms']:.1f}" if stats["cli_cold_median_ms"] is not None else "—"
        rss = f"{stats['cli_peak_rss_mb']:.1f}" if stats["cli_peak_rss_mb"] is not None else "—"
        lines.append(
            f"| `{fmt}` | {stats['files_measured']} | {py_ms} | {cli_ms} | {rss} | {stats['speedup_target']:.0f}x |"
        )

    # PDF Ground-Truth table baseline
    pdf_gt_items = [it for it in baseline["items"] if it.get("pdf_ground_truth")]
    if pdf_gt_items:
        lines.extend(
            [
                "",
                "## PDF Ground-Truth Baseline (Pinned MarkItDown v0.1.10)",
                "",
                "| Fixture | Metric | MarkItDown Score | Details |",
                "|---|---|---:|---|",
            ]
        )
        for it in pdf_gt_items:
            gt = it["pdf_ground_truth"]
            if "pdf_table" in gt:
                pt = gt["pdf_table"]
                lines.append(
                    f"| `{it['path']}` | Table Accuracy | {pt['table_accuracy_pct']:.1f}% | "
                    f"pos_f1={pt['positional_cell_f1']}, content_f1={pt['content_cell_f1']}, "
                    f"detected={pt['detected_tables']}/{pt['expected_tables']} |"
                )
            if "reading_order" in gt:
                ro = gt["reading_order"]
                lines.append(
                    f"| `{it['path']}` | Reading Order | {ro['reading_order_pct']:.1f}% | "
                    f"recall={ro['phrase_recall']}, pairwise_order={ro['pairwise_order_accuracy']} |"
                )

    # Comparison table (when markitfast was run)
    if comparison and comparison.get("format_comparison"):
        lines.extend(
            [
                "",
                "## markitfast vs Pinned MarkItDown Comparison",
                "",
                "Timing includes all selected normal files. Quality covers the listed synthetic fixtures.",
                "Each mode must convert every selected file, score every fixture and meet both targets.",
                "",
                "Exact matches compare each output with the reference Python Markdown, including whitespace.",
                "",
                "| Format | Mode | Files OK | Exact matches | Median (ms) | Peak RSS (MiB) | Speedup | Fixtures scored | Quality | Status |",
                "|---|---|---:|---:|---:|---:|---:|---:|---:|---|",
            ]
        )
        for mode, formats in comparison["format_comparison"].items():
            label = "CLI (cold)" if mode == "cli" else "Python (warm)"
            for fmt, c in sorted(formats.items()):
                files = f"{c['files_ok']}/{c['files_total']}"
                exact = f"{c['exact_markdown']}/{c['files_total']}"
                scored = f"{c['fixtures_scored']}/{c['fixtures_total']}"
                ms = f"{c['median_ms']:.3f}" if c["median_ms"] is not None else "—"
                rss = f"{c['peak_rss_mb']:.1f}" if c["peak_rss_mb"] is not None else "—"
                speed = c["speedup_vs_markitdown"]
                ratio = f"{speed:.2f}x" if speed is not None else "—"
                quality = f"{c['quality_pct']:.2f}%" if c["quality_pct"] is not None else "—"
                lines.append(
                    f"| `{fmt}` | {label} | {files} | {exact} | {ms} | {rss} | {ratio} | "
                    f"{scored} | {quality} | {c['status']} |"
                )

    lines.append("")
    out_path.write_text("\n".join(lines), encoding="utf-8")


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="markitfast golden-capture and benchmark runner.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--capture-baseline",
        action="store_true",
        help="Run pinned MarkItDown on fixtures + corpus and save goldens & baseline JSON.",
    )
    mode.add_argument(
        "--compare",
        action="store_true",
        help="Benchmark markitfast against the pinned MarkItDown baseline.",
    )
    parser.add_argument(
        "--ref-venv",
        type=Path,
        default=DEFAULT_REF_VENV,
        help=f"Pinned markitdown venv path (default: {DEFAULT_REF_VENV}).",
    )
    parser.add_argument(
        "--corpus-dir",
        type=Path,
        default=DEFAULT_CORPUS_DIR,
        help=f"Optional fetched corpus directory (default: {DEFAULT_CORPUS_DIR}).",
    )
    parser.add_argument(
        "--markitfast-bin",
        type=Path,
        default=None,
        help="CLI binary (auto-detected only when neither candidate is specified).",
    )
    parser.add_argument(
        "--markitfast-python",
        type=Path,
        default=None,
        help="Optional Python executable with markitfast installed for warm Python comparison.",
    )
    parser.add_argument("--warm-runs", type=int, default=5, help="Timed warm in-process runs per file (default: 5).")
    parser.add_argument("--cli-runs", type=int, default=3, help="Timed cold-start CLI runs per file (default: 3).")
    args = parser.parse_args(argv)

    if args.cli_runs < 1 or args.warm_runs < 1:
        parser.error("benchmark run counts must be positive")
    if args.markitfast_bin is None and args.markitfast_python is None:
        for cand in (REPO_ROOT / "target" / "release" / "markitfast", REPO_ROOT / "target" / "debug" / "markitfast"):
            if cand.exists():
                args.markitfast_bin = cand
                break

    if args.capture_baseline:
        return capture_baseline(args)
    return run_comparison(args)


if __name__ == "__main__":
    raise SystemExit(main())
