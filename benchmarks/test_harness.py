#!/usr/bin/env python3
"""Self-tests for markitfast benchmark scorer and fixture tooling."""

from __future__ import annotations

import json
from pathlib import Path
import sys

BENCHMARKS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(BENCHMARKS_DIR))
import score  # noqa: E402


def test_fixture_sizes_match_manifest() -> None:
    fixtures = BENCHMARKS_DIR.parent / "tests" / "fixtures"
    manifest = json.loads((fixtures / "manifest.json").read_text(encoding="utf-8"))
    for item in manifest["fixtures"]:
        path = fixtures / item["path"]
        assert path.stat().st_size == item["bytes"], item["path"]


def test_identical_markdown_scores_100() -> None:
    md = (
        "# Title\n\n"
        "Paragraph with [link](https://example.org) and `code`.\n\n"
        "* Item 1\n* Item 2\n\n"
        "| Col A | Col B |\n| --- | --- |\n| 1 | 2 |\n"
    )
    res = score.score_markdown(md, md)
    assert res["composite_pct"] == 100.0, res
    assert res["heading_f1"] == 1.0
    assert res["table_f1"] == 1.0
    assert res["list_f1"] == 1.0
    assert res["link_code_f1"] == 1.0


def test_empty_markdown_scores_100() -> None:
    res = score.score_markdown("", "   \n\n")
    assert res["composite_pct"] == 100.0


def test_missing_table_penalizes_score() -> None:
    ref = "# Report\n\n| Name | Value |\n| --- | --- |\n| Alpha | 10 |\n| Beta | 20 |\n"
    cand = "# Report\n\nAlpha 10\nBeta 20\n"
    res = score.score_markdown(ref, cand)
    assert res["table_f1"] == 0.0
    assert res["composite_pct"] < 85.0, res


def test_pdf_table_ground_truth_metric() -> None:
    gt = {
        "tables": [
            [
                ["Metric", "Baseline", "Target"],
                ["Latency (ms)", "18.5", "1.5"],
                ["Memory (MB)", "94.0", "12.0"],
            ]
        ]
    }
    good = (
        "| Metric | Baseline | Target |\n"
        "| --- | --- | --- |\n"
        "| Latency (ms) | 18.5 | 1.5 |\n"
        "| Memory (MB) | 94.0 | 12.0 |\n"
    )
    bad = "Metric Baseline Target\nLatency (ms) 18.5 1.5\nMemory (MB) 94.0 12.0\n"

    good_res = score.score_pdf_ground_truth(good, gt)["pdf_table"]
    bad_res = score.score_pdf_ground_truth(bad, gt)["pdf_table"]

    assert good_res["table_accuracy_pct"] == 100.0, good_res
    assert good_res["plain_text_cell_recall"] == 1.0, good_res
    assert bad_res["table_accuracy_pct"] == 0.0, bad_res
    assert bad_res["plain_text_cell_recall"] == 1.0, bad_res


def test_reading_order_detects_column_interleaving() -> None:
    gt = {
        "reading_order_phrases": [
            "Title",
            "Left one",
            "Left two",
            "Right one",
            "Right two",
        ]
    }
    ordered = "Title\n\nLeft one\nLeft two\n\nRight one\nRight two\n"
    interleaved = "Title\n\nLeft one\nRight one\nLeft two\nRight two\n"

    ord_res = score.score_pdf_ground_truth(ordered, gt)["reading_order"]
    int_res = score.score_pdf_ground_truth(interleaved, gt)["reading_order"]

    assert ord_res["reading_order_pct"] == 100.0, ord_res
    assert int_res["reading_order_pct"] < 100.0, int_res
    assert int_res["pairwise_order_accuracy"] < 1.0, int_res


def main() -> int:
    tests = [
        test_fixture_sizes_match_manifest,
        test_identical_markdown_scores_100,
        test_empty_markdown_scores_100,
        test_missing_table_penalizes_score,
        test_pdf_table_ground_truth_metric,
        test_reading_order_detects_column_interleaving,
    ]
    for fn in tests:
        fn()
        print(f"PASS {fn.__name__}")
    print(f"All {len(tests)} harness self-tests passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
