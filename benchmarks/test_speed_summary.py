"""Check that published speedups pair the same successful files on one machine."""

import unittest

from speed_summary import summarize_run


class SummaryTests(unittest.TestCase):
    def setUp(self):
        env = {"platform": "Linux", "machine": "aarch64", "cpu_count": 4}
        self.baseline = {"environment": env, "items": []}
        self.report = {
            "environment": env.copy(), "format_comparison": {"cli": {}, "py": {}},
            "markitfast_cli": {}, "markitfast_py": {"items": {}},
        }
        for key, fmt, ms in [("a", "pdf", 4), ("b", "pdf", 16), ("c", "audio", 8)]:
            item = {"format": fmt, "status": "ok"}
            ref = dict(item, id=key, kind="normal")
            self.baseline["items"].append(ref)
            for mode, group in [("cli_cold", self.report["markitfast_cli"]),
                                ("py_warm", self.report["markitfast_py"]["items"])]:
                if fmt == "audio" and mode == "cli_cold":
                    continue
                ref[mode] = {"median_ms": ms}
                group[key] = {**item, mode: {"median_ms": ms / 2}, f"ref_{mode}_ms": ms}

    def test_geometric_means_and_python_only(self):
        rows = summarize_run(self.baseline, self.report)
        self.assertEqual(rows["pdf"]["markitdown_cli_ms"], 8)
        self.assertEqual(rows["pdf"]["markitfast_py_ms"], 4)
        self.assertEqual(rows["audio"]["cli_files"], 0)
        self.assertIsNone(rows["audio"]["markitfast_cli_ms"])
        self.assertEqual(rows["audio"]["py_files"], 1)

    def test_mismatched_machine(self):
        self.report["environment"]["cpu_count"] = 2
        self.assertRaises(ValueError, summarize_run, self.baseline, self.report)

    def test_incomplete_inventory(self):
        del self.report["markitfast_cli"]["a"]
        self.assertRaises(ValueError, summarize_run, self.baseline, self.report)

    def test_duplicate_reference(self):
        self.baseline["items"].append(self.baseline["items"][0])
        self.assertRaises(ValueError, summarize_run, self.baseline, self.report)

    def test_reject_wrong_reference_or_failure(self):
        item = self.report["markitfast_cli"]["a"]
        for field, value in [("ref_cli_cold_ms", 2), ("status", "error"), ("format", "zip")]:
            with self.subTest(field=field):
                before = item[field]
                item[field] = value
                self.assertRaises(ValueError, summarize_run, self.baseline, self.report)
                item[field] = before

    def test_invalid_medians(self):
        for value in [None, 0, -1, float("inf"), float("nan"), True]:
            with self.subTest(value=value):
                self.report["markitfast_cli"]["a"]["cli_cold"]["median_ms"] = value
                self.assertRaises(ValueError, summarize_run, self.baseline, self.report)


if __name__ == "__main__":
    unittest.main()
