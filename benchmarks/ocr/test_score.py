#!/usr/bin/env python3
"""Unit tests for benchmarks/ocr/score.py.

Runnable via either:
    python3 -m unittest benchmarks/ocr/test_score.py
    pytest benchmarks/ocr/test_score.py
"""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import score  # noqa: E402


class TestNormalization(unittest.TestCase):
    def test_nfkc_and_dashes(self) -> None:
        raw = "ﬁle\u2010name \u2013 range \u2014 dash \u2212 minus \ufffe soft \x02 ctrl"
        self.assertEqual(score.norm(raw), "file-name - range - dash - minus - soft - ctrl")

    def test_quotes_normalized(self) -> None:
        raw = "\u201cHello,\u201d she said, \u2018it\u2019s `fine`."
        self.assertEqual(score.norm(raw), '"Hello," she said, \'it\'s \'fine\'.')

    def test_bullets_and_rules(self) -> None:
        raw = "• item one\n* item two\n=====\n-----\n_____\nend"
        self.assertEqual(score.norm(raw), "item one item two end")

    def test_plain_strips_html_and_markdown_escapes(self) -> None:
        markup = (
            "<table><tr><td>Total &amp; Tax</td><td>\\$1,234.56</td></tr></table>"
            "<br/>**Bold** __Strong__ \\*literal\\*"
        )
        cleaned = score.plain(markup)
        self.assertIn("Total & Tax", cleaned)
        self.assertIn("$1,234.56", cleaned)
        self.assertIn("Bold Strong *literal*", cleaned)
        self.assertNotIn("<td>", cleaned)

    def test_normalize_for_scoring_drops_lone_headings_and_pipes(self) -> None:
        raw = "# TECHNICAL REPORT\n## Page 1\n| Col A | Col B |\n- item\nC# code"
        self.assertEqual(
            score.normalize_for_scoring(raw),
            "TECHNICAL REPORT Page 1 Col A Col B item C# code",
        )

    def test_empty_and_whitespace_only(self) -> None:
        self.assertEqual(score.norm(""), "")
        self.assertEqual(score.norm("   \n\t  "), "")
        self.assertEqual(score.normalize_for_scoring("   "), "")


class TestLevenshtein(unittest.TestCase):
    def test_identical(self) -> None:
        self.assertEqual(score.levenshtein("hello world", "hello world"), 0)

    def test_empty_inputs(self) -> None:
        self.assertEqual(score.levenshtein("", ""), 0)
        self.assertEqual(score.levenshtein("", "abc"), 3)
        self.assertEqual(score.levenshtein("abc", ""), 3)

    def test_edits(self) -> None:
        self.assertEqual(score.levenshtein("kitten", "sitting"), 3)
        self.assertEqual(score.levenshtein("ab", "ba"), 2)

    def test_two_column_order_sensitivity(self) -> None:
        truth = "left column first right column second"
        swapped = "right column second left column first"
        self.assertEqual(score.levenshtein(truth, truth), 0)
        self.assertGreaterEqual(score.levenshtein(truth, swapped), 20)


class TestScoring(unittest.TestCase):
    def test_exact_match(self) -> None:
        text = "Invoice INV-2024-001 Total: $5,000.00 due 01/15/2024."
        ps = score.score_page("clean__inv", text, text)
        self.assertEqual(ps.word_errors, 0)
        self.assertEqual(ps.missed_numbers, 0)
        self.assertEqual(ps.char_errors, 0)
        self.assertEqual(ps.word_error_pct, 0.0)
        self.assertEqual(ps.number_error_pct, 0.0)
        self.assertEqual(ps.truth_numbers, 3)

    def test_word_error_uses_max_of_missed_and_extra(self) -> None:
        # Truth has 4 words; hyp misses 1 ("fox") and adds 3 ("very", "fast", "cat")
        ps = score.score_page("clean__ex", "the quick brown fox", "the quick brown very fast cat")
        self.assertEqual(ps.truth_words, 4)
        self.assertEqual(ps.missed_words, 1)
        self.assertEqual(ps.extra_words, 3)
        self.assertEqual(ps.word_errors, 3)
        self.assertAlmostEqual(ps.word_error_pct, 75.0)

    def test_number_error_rate(self) -> None:
        truth = "Order 1001 qty 25 price $19.99 date 2024-05-01"
        # 4 numeric tokens: 1001, 25, $19.99, 2024-05-01. Miss 2 of them.
        hyp = "Order 1001 qty 26 price $19.99 date 2024-05-02"
        ps = score.score_page("scan__ord", truth, hyp)
        self.assertEqual(ps.truth_numbers, 4)
        self.assertEqual(ps.missed_numbers, 2)
        self.assertAlmostEqual(ps.number_error_pct, 50.0)

    def test_no_numbers_no_division_by_zero(self) -> None:
        ps = score.score_page("clean__prose", "hello world", "hello there")
        self.assertEqual(ps.truth_numbers, 0)
        self.assertEqual(ps.missed_numbers, 0)
        self.assertEqual(ps.number_error_pct, 0.0)

    def test_empty_hypothesis_on_non_blank_page(self) -> None:
        ps = score.score_page("fax__empty", "alpha 42 beta", "")
        self.assertEqual(ps.truth_words, 3)
        self.assertEqual(ps.word_errors, 3)
        self.assertEqual(ps.truth_numbers, 1)
        self.assertEqual(ps.missed_numbers, 1)
        self.assertAlmostEqual(ps.word_error_pct, 100.0)
        self.assertAlmostEqual(ps.number_error_pct, 100.0)

    def test_blank_page_scoring(self) -> None:
        ps_clean = score.score_page("blank__blank", "", "   \n ")
        self.assertTrue(ps_clean.is_blank)
        self.assertEqual(ps_clean.hyp_chars, 0)

        ps_halluc = score.score_page("blankfax__blank", "", "noise text")
        self.assertTrue(ps_halluc.is_blank)
        self.assertEqual(ps_halluc.hyp_chars, len("noise text"))
        self.assertEqual(ps_halluc.extra_words, 2)

    def test_markup_vs_plain_equivalence(self) -> None:
        truth = "# INVOICE\nTotal: $5,000.00"
        markup = "# INVOICE\n\n**Total:** \\$5,000.00"
        ps = score.score_page("scan__inv", truth, markup, is_markup=True)
        self.assertEqual(ps.word_errors, 0)
        self.assertEqual(ps.missed_numbers, 0)
        self.assertEqual(ps.char_errors, 0)

    def test_punctuation_attached_to_words(self) -> None:
        # Punctuation attached to words is preserved, matching score.py / score2.py.
        ps = score.score_page("clean__punc", "Hello, world!", "Hello world")
        self.assertEqual(ps.word_errors, 2)

    def test_score_run_end_to_end(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            (tdir / "clean__p1.txt").write_text("Total 100 items\n", encoding="utf-8")
            (tdir / "scan__p2.txt").write_text("Balance $42.50\n", encoding="utf-8")
            (tdir / "blank__b1.txt").write_text("", encoding="utf-8")

            run_data = {
                "engine": "dummy",
                "load_ms": 12.5,
                "pages": [
                    {"img": "img/clean__p1.png", "ms": [10.0, 20.0], "markup": "**Total** 100 items"},
                    {"img": "img/scan__p2.png", "ms": [30.0], "markup": "Balance \\$42.50"},
                    {"img": "img/blank__b1.png", "ms": [5.0], "markup": ""},
                ],
            }
            report = score.score_run(run_data, tdir)
            self.assertEqual(report["engine"], "dummy")
            self.assertEqual(report["summary"]["ALL"]["word_error_pct"], 0.0)
            self.assertEqual(report["summary"]["ALL"]["number_error_pct"], 0.0)
            self.assertEqual(report["summary"]["ALL"]["pages"], 2)
            self.assertEqual(len(report["blanks"]), 1)
            self.assertEqual(report["blanks"][0]["hyp_chars"], 0)


if __name__ == "__main__":
    unittest.main()
