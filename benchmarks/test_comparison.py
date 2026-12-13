"""Regression tests for matched CLI and Python comparison reporting."""

from __future__ import annotations

import hashlib
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.jobs = [
            job
            for job in bench.load_fixture_jobs()
            if job["format"] == "csv" and job["kind"] == "normal"
        ]
        self.first, self.second = [job["id"] for job in self.jobs]
        path = bench.BENCHMARKS_DIR / "baseline_markitdown.json"
        baseline = json.loads(path.read_bytes())
        baseline["items"] = [
            rec for rec in baseline["items"] if rec["id"] in (self.first, self.second)
        ]
        (self.root / path.name).write_text(json.dumps(baseline), encoding="utf-8")
        self.refs = {item["id"]: item for item in baseline["items"]}
        self.goldens = bench.load_goldens(self.jobs, self.refs)

    def compare(self, second, both=False):
        args = ["--compare", "--markitfast-python", sys.executable]
        if both:
            args.extend(["--markitfast-bin", sys.executable])
        cli = {
            jid: {
                "status": "ok",
                "error": None,
                "markdown": md,
                "cli_cold": {"median_ms": 1},
            }
            for jid, md in self.goldens.items()
        }
        items = [
            {
                **job,
                "status": "ok" if md is not None else "error",
                "markdown": md,
                "markdown_sha256": hashlib.sha256(md.encode()).hexdigest()
                if md is not None
                else None,
                "py_warm": {"median_ms": 0.01},
            }
            for job, md in zip(self.jobs, [self.goldens[self.first], second])
        ]
        py = {"items": items, "init_ms": 1, "process_peak_rss_mb": 10}
        env = json.loads((self.root / "baseline_markitdown.json").read_bytes())[
            "environment"
        ]
        for name in ("pandoc", "docling", "anydoc"):
            env["tools"][name]["available"] = False
        with (
            patch.object(bench, "BENCHMARKS_DIR", self.root),
            patch.object(bench, "load_fixture_jobs", return_value=self.jobs),
            patch.object(bench, "probe_environment", return_value=env),
            patch.object(bench, "_run_py_warm_worker", return_value=py),
            patch.object(bench, "benchmark_cli_cold", return_value=cli),
            redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(bench.main(args), 0)
        return json.loads((self.root / "latest_report.json").read_bytes())[
            "format_comparison"
        ]

    def test_python_scores_all_fixtures(self):
        formats = self.compare("")
        self.assertEqual(set(formats), {"py"})
        self.assertEqual(formats["py"]["csv"]["quality_pct"], 50.0)
        self.assertEqual(formats["py"]["csv"]["status"], "FAIL")
        self.assertIn("50.00% | FAIL", (self.root / "REPORT.md").read_text())

    def test_python_can_pass_on_its_own(self):
        formats = self.compare(self.goldens[self.second])
        self.assertEqual(formats["py"]["csv"]["status"], "PASS")
        self.assertIn("Python (warm) | 2/2", (self.root / "REPORT.md").read_text())

    def test_whitespace_preserves_quality_but_changes_exact_match(self):
        formats = self.compare(self.goldens[self.second] + "\n", both=True)
        self.assertEqual(formats["py"]["csv"]["quality_pct"], 100.0)
        self.assertEqual(formats["py"]["csv"]["exact_markdown"], 1)
        self.assertEqual(formats["cli"]["csv"]["exact_markdown"], 2)

    def test_cli_success_cannot_mask_python_failure(self):
        formats = self.compare(None, both=True)
        self.assertEqual(formats["cli"]["csv"]["status"], "PASS")
        py = formats["py"]["csv"]
        self.assertEqual((py["files_ok"], py["files_total"]), (1, 2))
        self.assertEqual((py["fixtures_scored"], py["fixtures_total"]), (1, 2))
        self.assertEqual(py["status"], "FAIL")

    def test_missing_measurements_and_rounding(self):
        good = {
            "status": "ok",
            "py_warm": {"median_ms": 1},
            "py_speedup": 10,
            "quality": {"composite_pct": 100},
        }
        for changes in (
            None,
            {"py_speedup": None},
            {"py_speedup": 9.999},
            {"quality": None},
        ):
            with self.subTest(changes=changes):
                data = {self.first: good}
                if changes:
                    data[self.second] = {**good, **changes}
                row = bench.summarize_mode(self.jobs, data, "py")["csv"]
                self.assertEqual(row["status"], "FAIL")

    def test_invalid_cli_bytes_cannot_be_scored_as_replacement_characters(self):
        with patch.object(
            bench, "_run_with_time", return_value=(0, b"\xff", b"", 1, None)
        ):
            results = bench.benchmark_cli_cold(
                Path(sys.executable), self.jobs, cli_runs=1, capture_output=True
            )
        self.assertEqual(results[self.first]["status"], "error")
        self.assertNotIn("markdown", results[self.first])

    def test_fixture_inventory_and_golden_integrity(self):
        with self.assertRaisesRegex(ValueError, "fixture IDs"):
            bench.load_goldens(self.jobs[:1], self.refs)
        with patch.object(bench, "GOLDEN_DIR", self.root):
            for job in self.jobs:
                dest = bench.golden_path_for_fixture(job["path"])
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(self.goldens[job["id"]].encode("utf-8"))
            self.assertEqual(bench.load_goldens(self.jobs, self.refs), self.goldens)
            dest.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "golden Markdown"):
                bench.load_goldens(self.jobs, self.refs)
            dest.unlink()
            with self.assertRaises(FileNotFoundError):
                bench.load_goldens(self.jobs, self.refs)


if __name__ == "__main__":
    unittest.main()
