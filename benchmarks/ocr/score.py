#!/usr/bin/env python3
"""OCR benchmark scorer matching Phase 0 methodology (score.py / score2.py).

Computes order-independent word error rate (multiset symmetric max error),
number error rate (missed tokens containing any ASCII digit), and Myers
bit-parallel Levenshtein character error rate (order-sensitive, used for
2-column reading-order checks).

Do NOT alter normalization or error formulas to tune numbers.
"""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from dataclasses import asdict, dataclass
import html
import json
from pathlib import Path
import re
import statistics
import sys
import unicodedata


_DASH_RE = re.compile("[\u2010\u2011\u2012\u2013\u2014\u2212]")
_SQUOTE_RE = re.compile("[\u2018\u2019`\u00b4]")
_DQUOTE_RE = re.compile("[\u201c\u201d]")
_BULLET_PREFIX_RE = re.compile(r"[\u2022\u00b7\u25cf\u25aa\u25a1\u2610*+](?=\s)")
_RULE_RE = re.compile(r"[=_\-]{4,}")
_HTML_BREAK_RE = re.compile(r"<br\s*/?>|</(p|h\d|td|th|tr|li|div|table)>")
_HTML_TAG_RE = re.compile(r"</?[a-zA-Z][^<>]*>")
_MD_ESCAPE_RE = re.compile(r"\\([$#*_%&<>\[\]()~`|+.\-!{}])")
_MD_EMPH_RE = re.compile(r"\*\*|__")
_LONE_MARKER_RE = re.compile(r"(?<!\S)(#+|[-\u2022\u00b7\u25cf\u25aa\u25a1\u2610*+|])(?!\S)")
_DIGIT_RE = re.compile(r"\d")


def norm(text: str) -> str:
    """Normalize Unicode punctuation, bullets, horizontal rules, and whitespace."""
    s = (
        unicodedata.normalize("NFKC", text)
        .replace("\u2010", "-")
        .replace("\ufffe", "-")
        .replace("\x02", "-")
    )
    s = _DASH_RE.sub("-", s)
    s = _SQUOTE_RE.sub("'", s)
    s = _DQUOTE_RE.sub('"', s)
    s = _BULLET_PREFIX_RE.sub(" ", s)
    s = _RULE_RE.sub(" ", s)
    return " ".join(s.split())


def plain(markup: str) -> str:
    """Strip HTML tags and Markdown escapes/bold markers from markup output."""
    s = _HTML_BREAK_RE.sub("\n", markup)
    s = _HTML_TAG_RE.sub("", s)
    s = html.unescape(s)
    s = _MD_ESCAPE_RE.sub(r"\1", s)
    s = _MD_EMPH_RE.sub("", s)
    return s


def normalize_for_scoring(text: str, *, is_markup: bool = False) -> str:
    """Shared normalization applied to truth and every engine's output.

    When ``is_markup`` is True, HTML/Markdown formatting is stripped first
    via :func:`plain`. Standalone heading marks (``#``) and lone bullets/pipes
    are dropped so plain-text and Markdown engines are scored on the same text.
    """
    if is_markup:
        text = plain(text)
    return " ".join(_LONE_MARKER_RE.sub(" ", norm(text)).split())


def levenshtein(a: str, b: str) -> int:
    """Myers bit-parallel Levenshtein edit distance between two strings."""
    if not a:
        return len(b)
    pe: dict[str, int] = defaultdict(int)
    for i, ch in enumerate(a):
        pe[ch] |= 1 << i
    m = len(a)
    mask = (1 << m) - 1
    pv = mask
    mv = 0
    score = m
    hb = 1 << (m - 1)
    for ch in b:
        eq = pe[ch]
        xv = eq | mv
        xh = (((eq & pv) + pv) ^ pv) | eq
        ph = mv | (~(xh | pv) & mask)
        mh = pv & xh
        if ph & hb:
            score += 1
        if mh & hb:
            score -= 1
        ph = ((ph << 1) | 1) & mask
        mh = (mh << 1) & mask
        pv = mh | (~(xv | ph) & mask)
        mv = ph & xv
    return score


def is_number_token(token: str) -> bool:
    """Return True if ``token`` contains at least one ASCII digit."""
    return bool(_DIGIT_RE.search(token))


@dataclass(frozen=True)
class PageScore:
    """Per-page scoring counts."""

    page_id: str
    category: str
    is_blank: bool
    truth_words: int
    word_errors: int
    missed_words: int
    extra_words: int
    truth_numbers: int
    missed_numbers: int
    truth_chars: int
    char_errors: int
    hyp_chars: int
    median_ms: float | None = None

    @property
    def word_error_pct(self) -> float:
        """Percentage of words wrong (0.0 when truth has no words)."""
        return (100.0 * self.word_errors / self.truth_words) if self.truth_words else 0.0

    @property
    def number_error_pct(self) -> float:
        """Percentage of numeric tokens missed (0.0 when truth has no numbers)."""
        return (100.0 * self.missed_numbers / self.truth_numbers) if self.truth_numbers else 0.0

    @property
    def char_error_pct(self) -> float:
        """Percentage of character edits (0.0 when truth is empty)."""
        return (100.0 * self.char_errors / self.truth_chars) if self.truth_chars else 0.0


def score_page(
    page_id: str,
    truth_raw: str,
    hyp_raw: str,
    *,
    is_markup: bool = False,
    category: str | None = None,
    median_ms: float | None = None,
) -> PageScore:
    """Score a single OCR page against its reference truth."""
    cat = category if category is not None else page_id.split("__", 1)[0]
    is_blank = cat.startswith("blank")
    truth = normalize_for_scoring(truth_raw, is_markup=False)
    hyp = normalize_for_scoring(hyp_raw, is_markup=is_markup)

    if is_blank:
        return PageScore(
            page_id=page_id,
            category=cat,
            is_blank=True,
            truth_words=0,
            word_errors=len(hyp.split()),
            missed_words=0,
            extra_words=len(hyp.split()),
            truth_numbers=0,
            missed_numbers=0,
            truth_chars=0,
            char_errors=len(hyp),
            hyp_chars=len(hyp),
            median_ms=median_ms,
        )

    truth_tokens = truth.split()
    hyp_tokens = hyp.split()
    a = Counter(truth_tokens)
    b = Counter(hyp_tokens)
    missed = a - b
    extra = b - a
    miss_count = sum(missed.values())
    extra_count = sum(extra.values())
    word_errors = max(miss_count, extra_count)

    num_truth = sum(1 for tok in truth_tokens if is_number_token(tok))
    num_missed = sum(v for tok, v in missed.items() if is_number_token(tok))

    return PageScore(
        page_id=page_id,
        category=cat,
        is_blank=False,
        truth_words=len(truth_tokens),
        word_errors=word_errors,
        missed_words=miss_count,
        extra_words=extra_count,
        truth_numbers=num_truth,
        missed_numbers=num_missed,
        truth_chars=len(truth),
        char_errors=levenshtein(truth, hyp),
        hyp_chars=len(hyp),
        median_ms=median_ms,
    )


def _extract_hyp(page_entry: dict) -> tuple[str, bool]:
    """Return ``(raw_text, is_markup)`` from a runner result page entry."""
    if "markup" in page_entry:
        return page_entry["markup"] or "", True
    if "text" in page_entry:
        return page_entry["text"] or "", False
    if "lines" in page_entry:
        return "\n".join(line["t"] for line in page_entry["lines"]), False
    return "", False


def _aggregate(scores: list[PageScore]) -> dict:
    """Aggregate a list of non-blank :class:`PageScore` entries."""
    tw = sum(s.truth_words for s in scores)
    we = sum(s.word_errors for s in scores)
    tn = sum(s.truth_numbers for s in scores)
    nm = sum(s.missed_numbers for s in scores)
    tc = sum(s.truth_chars for s in scores)
    ce = sum(s.char_errors for s in scores)
    times = [s.median_ms for s in scores if s.median_ms is not None]
    return {
        "pages": len(scores),
        "truth_words": tw,
        "word_errors": we,
        "word_error_pct": round(100.0 * we / tw, 4) if tw else 0.0,
        "truth_numbers": tn,
        "missed_numbers": nm,
        "number_error_pct": round(100.0 * nm / tn, 4) if tn else 0.0,
        "truth_chars": tc,
        "char_errors": ce,
        "char_error_pct": round(100.0 * ce / tc, 4) if tc else 0.0,
        "median_ms": round(statistics.median(times), 2) if times else None,
        "total_ms": round(sum(times), 2) if times else None,
    }


def score_run(
    run_data: dict,
    truth_dir: Path,
    *,
    engine_name: str | None = None,
) -> dict:
    """Score a full engine run JSON against ``truth_dir``."""
    name = engine_name or run_data.get("engine", "unknown")
    pages: list[PageScore] = []
    errors: list[dict] = []

    for entry in run_data.get("pages", []):
        img_name = Path(entry["img"]).stem
        page_id = entry.get("page_id", img_name)
        if entry.get("err"):
            errors.append({"page_id": page_id, "err": entry["err"]})
        truth_path = truth_dir / f"{page_id}.txt"
        with truth_path.open(encoding="utf-8", newline="") as fh:
            truth_raw = fh.read()
        hyp_raw, is_markup = _extract_hyp(entry)
        ms_list = entry.get("ms") or []
        med_ms = statistics.median(ms_list) if ms_list else None
        pages.append(score_page(page_id, truth_raw, hyp_raw, is_markup=is_markup, median_ms=med_ms))

    non_blank = [p for p in pages if not p.is_blank]
    blanks = [p for p in pages if p.is_blank]
    categories = sorted({p.category for p in non_blank})

    by_category = {
        cat: _aggregate([p for p in non_blank if p.category == cat]) for cat in categories
    }
    by_category["ALL"] = _aggregate(non_blank)

    two_col = [p for p in non_blank if "2col" in p.page_id]

    return {
        "engine": name,
        "load_ms": run_data.get("load_ms", run_data.get("load")),
        "max_rss_bytes": run_data.get("max_rss_bytes", run_data.get("rss")),
        "errors": errors,
        "summary": by_category,
        "two_col_char_error_pct": {p.page_id: round(p.char_error_pct, 1) for p in two_col},
        "blanks": [
            {"page_id": p.page_id, "category": p.category, "hyp_chars": p.hyp_chars}
            for p in blanks
        ],
        "pages": [asdict(p) for p in pages],
    }


def _format_summary_line(report: dict) -> str:
    """Format a compact one-line summary matching Phase 0 output."""
    summary = report["summary"]
    order = [c for c in ("clean", "poor", "fax", "scan", "ALL") if c in summary]
    for cat in summary:
        if cat not in order:
            order.append(cat)

    parts = []
    for cat in order:
        s = summary[cat]
        ms_str = f" {s['median_ms']:5.0f}ms" if s["median_ms"] is not None else ""
        parts.append(
            f"{cat}: W{s['word_error_pct']:5.1f}% N{s['number_error_pct']:5.1f}% "
            f"C{s['char_error_pct']:5.1f}%{ms_str}"
        )
    blank_str = [(b["category"], b["hyp_chars"]) for b in report["blanks"]]
    return f"{report['engine']:16s} | " + " | ".join(parts) + f" | blank={blank_str}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Score OCR benchmark results against truth files.")
    parser.add_argument(
        "--truth-dir",
        type=Path,
        default=Path("tmp/ocr-ref/pages/truth"),
        help="Directory containing <page_id>.txt ground-truth files.",
    )
    parser.add_argument(
        "--results",
        type=Path,
        nargs="+",
        required=True,
        help="One or more engine result JSON files produced by run_engine.py.",
    )
    parser.add_argument(
        "--per-page",
        action="store_true",
        help="Print per-page word/char error breakdown.",
    )
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Optional path to write full machine-readable scoring report JSON.",
    )
    args = parser.parse_args(argv)

    reports = []
    for res_path in args.results:
        run_data = json.loads(res_path.read_text(encoding="utf-8"))
        engine_name = run_data.get("engine") or res_path.stem
        report = score_run(run_data, args.truth_dir, engine_name=engine_name)
        reports.append(report)
        if report["errors"]:
            for err in report["errors"]:
                print(f"ERR {engine_name} {err['page_id']}: {err['err']}", file=sys.stderr)
        print(_format_summary_line(report))
        if report["two_col_char_error_pct"]:
            print(f"  2-col char err %: {report['two_col_char_error_pct']}")

    if args.per_page and reports:
        print()
        names = [r["engine"] for r in reports]
        print("page".ljust(32), *[n[:14].rjust(14) for n in names])
        page_ids = sorted(
            {p["page_id"] for r in reports for p in r["pages"] if not p["is_blank"]}
        )
        by_eng = [
            {p["page_id"]: p for p in r["pages"]}
            for r in reports
        ]
        for pid in page_ids:
            cols = []
            for lookup in by_eng:
                p = lookup.get(pid)
                if p is None or p["truth_words"] == 0:
                    cols.append("n/a".rjust(14))
                else:
                    w_pct = 100.0 * p["word_errors"] / p["truth_words"]
                    c_pct = 100.0 * p["char_errors"] / p["truth_chars"] if p["truth_chars"] else 0.0
                    cols.append(f"{w_pct:5.1f}/{c_pct:5.1f}%".rjust(14))
            print(pid.ljust(32), *cols)

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(reports, indent=2) + "\n", encoding="utf-8")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
