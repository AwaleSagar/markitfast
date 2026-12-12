#!/usr/bin/env python3
"""Reproducible Markdown quality scorer for markitfast vs MarkItDown reference.

Computes:
  1. Normalized text similarity (token F1 + sequence similarity on stripped text)
  2. Heading preservation F1 (level + heading text)
  3. Table structure & cell F1 (GFM Markdown tables)
  4. List structure preservation F1 (unordered + ordered list items)
  5. Link & code preservation F1 (Markdown links + fenced/inline code)
  6. Weighted composite quality score in [0.0, 100.0]
  7. Dedicated PDF table & reading-order accuracy against ground-truth cells
     in ``benchmarks/pdf_table_ground_truth.json`` (so markitfast can be scored
     directly against exact ground truth, not only against upstream markitdown).

Usage:
    python benchmarks/score.py --reference golden.md --candidate out.md
    python benchmarks/score.py --candidate out.md --ground-truth benchmarks/pdf_table_ground_truth.json --fixture pdf/sample_bordered_table.pdf
"""

from __future__ import annotations

import argparse
from collections import Counter
from difflib import SequenceMatcher
import json
from pathlib import Path
import re
import sys
from typing import Any, Dict, List, Optional, Sequence, Tuple


# ---------------------------------------------------------------------------
# Normalization & Markdown structure extractors
# ---------------------------------------------------------------------------

_FENCE_RE = re.compile(r"^(`{3,}|~{3,})([^\n]*)$")
_HEADING_RE = re.compile(r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$")
_LIST_ITEM_RE = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+(.*)$")
_LINK_RE = re.compile(r"(?<!!)\[([^\]]+)\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
_INLINE_CODE_RE = re.compile(r"`([^`\n]+)`")
_TABLE_SEP_CELL_RE = re.compile(r"^:?-{1,}:?$")
_MD_SYNTAX_RE = re.compile(r"[`*_~#>\[\]()|]|<!--.*?-->", re.DOTALL)


def normalize_text(text: str) -> str:
    """Normalize whitespace and case for content comparison."""
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    text = re.sub(r"\s+", " ", text).strip().lower()
    return text


def strip_markdown_to_plain(md: str) -> str:
    """Reduce Markdown markup to normalized plain text tokens."""
    # Remove HTML comments
    text = re.sub(r"<!--.*?-->", " ", md, flags=re.DOTALL)
    # Keep link labels, drop URLs
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)
    # Strip HTML tags (e.g. <u>)
    text = re.sub(r"</?[a-zA-Z][^>]*>", " ", text)
    # Strip table separator lines
    lines = []
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("|") and all(
            _TABLE_SEP_CELL_RE.match(c.strip())
            for c in stripped.strip("|").split("|")
            if c.strip()
        ):
            continue
        lines.append(line)
    text = "\n".join(lines)
    text = _MD_SYNTAX_RE.sub(" ", text)
    return normalize_text(text)


def tokenize(text: str) -> List[str]:
    return re.findall(r"[\w]+", text.lower(), flags=re.UNICODE)


def multiset_f1(ref_items: Sequence[Any], cand_items: Sequence[Any]) -> float:
    """Compute F1 over multisets (handles duplicates cleanly)."""
    if not ref_items and not cand_items:
        return 1.0
    if not ref_items or not cand_items:
        return 0.0
    rc = Counter(ref_items)
    cc = Counter(cand_items)
    overlap = sum((rc & cc).values())
    precision = overlap / len(cand_items)
    recall = overlap / len(ref_items)
    if precision + recall == 0.0:
        return 0.0
    return 2.0 * precision * recall / (precision + recall)


def extract_headings(md: str) -> List[Tuple[int, str]]:
    """Extract (level, normalized_text) outside fenced code blocks."""
    headings: List[Tuple[int, str]] = []
    in_fence = False
    fence_char = ""
    for line in md.splitlines():
        fm = _FENCE_RE.match(line.strip())
        if fm:
            if not in_fence:
                in_fence = True
                fence_char = fm.group(1)[0]
            elif fm.group(1)[0] == fence_char:
                in_fence = False
            continue
        if in_fence:
            continue
        hm = _HEADING_RE.match(line)
        if hm:
            headings.append((len(hm.group(1)), strip_markdown_to_plain(hm.group(2))))
    return headings


def _split_table_row(line: str) -> List[str]:
    s = line.strip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|") and not s.endswith("\\|"):
        s = s[:-1]
    # Split on unescaped pipes
    cells = re.split(r"(?<!\\)\|", s)
    return [c.replace("\\|", "|").strip() for c in cells]


def _is_separator_row(cells: List[str]) -> bool:
    return bool(cells) and all(_TABLE_SEP_CELL_RE.match(c.strip()) for c in cells if c.strip() != "") and any(
        "-" in c for c in cells
    )


def extract_tables(md: str) -> List[List[List[str]]]:
    """Extract all GFM Markdown tables as lists of rows (excluding separator row)."""
    lines = md.splitlines()
    tables: List[List[List[str]]] = []
    in_fence = False
    fence_char = ""
    i = 0
    while i < len(lines):
        line = lines[i]
        fm = _FENCE_RE.match(line.strip())
        if fm:
            if not in_fence:
                in_fence = True
                fence_char = fm.group(1)[0]
            elif fm.group(1)[0] == fence_char:
                in_fence = False
            i += 1
            continue
        if in_fence:
            i += 1
            continue

        if "|" in line and i + 1 < len(lines) and "|" in lines[i + 1]:
            header = _split_table_row(line)
            sep = _split_table_row(lines[i + 1])
            if len(header) >= 1 and _is_separator_row(sep):
                rows = [header]
                i += 2
                while i < len(lines) and "|" in lines[i] and lines[i].strip():
                    rows.append(_split_table_row(lines[i]))
                    i += 1
                tables.append(rows)
                continue
        i += 1
    return tables


def extract_list_items(md: str) -> List[str]:
    """Extract normalized bullet and numbered list items outside code fences."""
    items: List[str] = []
    in_fence = False
    fence_char = ""
    for line in md.splitlines():
        fm = _FENCE_RE.match(line.strip())
        if fm:
            if not in_fence:
                in_fence = True
                fence_char = fm.group(1)[0]
            elif fm.group(1)[0] == fence_char:
                in_fence = False
            continue
        if in_fence:
            continue
        lm = _LIST_ITEM_RE.match(line)
        if lm:
            items.append(strip_markdown_to_plain(lm.group(1)))
    return items


def extract_links(md: str) -> List[Tuple[str, str]]:
    """Extract (normalized_label, normalized_url) pairs outside code fences."""
    links: List[Tuple[str, str]] = []
    in_fence = False
    fence_char = ""
    for line in md.splitlines():
        fm = _FENCE_RE.match(line.strip())
        if fm:
            if not in_fence:
                in_fence = True
                fence_char = fm.group(1)[0]
            elif fm.group(1)[0] == fence_char:
                in_fence = False
            continue
        if in_fence:
            continue
        for label, url in _LINK_RE.findall(line):
            links.append((strip_markdown_to_plain(label), url.strip()))
    return links


def extract_code_snippets(md: str) -> List[str]:
    """Extract fenced code blocks and inline code spans."""
    snippets: List[str] = []
    in_fence = False
    fence_char = ""
    buf: List[str] = []
    for line in md.splitlines():
        fm = _FENCE_RE.match(line.strip())
        if fm:
            if not in_fence:
                in_fence = True
                fence_char = fm.group(1)[0]
                buf = []
            elif fm.group(1)[0] == fence_char:
                in_fence = False
                code = normalize_text("\n".join(buf))
                if code:
                    snippets.append(code)
            continue
        if in_fence:
            buf.append(line)
        else:
            for inline in _INLINE_CODE_RE.findall(line):
                norm = normalize_text(inline)
                if norm:
                    snippets.append(norm)
    return snippets


# ---------------------------------------------------------------------------
# Scoring functions
# ---------------------------------------------------------------------------


def _table_cell_tuples(tables: List[List[List[str]]]) -> Tuple[List[Tuple[int, int, int, str]], List[str]]:
    positional: List[Tuple[int, int, int, str]] = []
    bag: List[str] = []
    for t_idx, table in enumerate(tables):
        for r_idx, row in enumerate(table):
            for c_idx, cell in enumerate(row):
                norm = normalize_text(cell)
                if norm:
                    positional.append((t_idx, r_idx, c_idx, norm))
                    bag.append(norm)
    return positional, bag


def score_markdown(reference: str, candidate: str) -> Dict[str, Any]:
    """Score candidate Markdown against a golden reference Markdown string.

    Returns component scores in [0.0, 1.0] plus ``composite_pct`` in [0.0, 100.0].
    """
    ref_plain = strip_markdown_to_plain(reference)
    cand_plain = strip_markdown_to_plain(candidate)

    if not ref_plain and not cand_plain:
        return {
            "composite_pct": 100.0,
            "text_similarity": 1.0,
            "token_f1": 1.0,
            "sequence_ratio": 1.0,
            "heading_f1": None,
            "table_f1": None,
            "list_f1": None,
            "link_code_f1": None,
            "details": {"both_empty": True},
        }

    ref_tokens = tokenize(ref_plain)
    cand_tokens = tokenize(cand_plain)
    tok_f1 = multiset_f1(ref_tokens, cand_tokens)

    # Cap SequenceMatcher inputs on huge docs to keep scoring fast & deterministic
    seq_ratio = SequenceMatcher(None, ref_plain[:20000], cand_plain[:20000]).ratio()
    text_sim = 0.6 * tok_f1 + 0.4 * seq_ratio

    # Headings
    ref_h = extract_headings(reference)
    cand_h = extract_headings(candidate)
    heading_f1: Optional[float] = None
    if ref_h or cand_h:
        exact_h = multiset_f1(ref_h, cand_h)
        text_only_h = multiset_f1([t for _, t in ref_h], [t for _, t in cand_h])
        heading_f1 = 0.7 * exact_h + 0.3 * text_only_h

    # Tables
    ref_tables = extract_tables(reference)
    cand_tables = extract_tables(candidate)
    table_f1: Optional[float] = None
    if ref_tables or cand_tables:
        ref_pos, ref_bag = _table_cell_tuples(ref_tables)
        cand_pos, cand_bag = _table_cell_tuples(cand_tables)
        pos_f1 = multiset_f1(ref_pos, cand_pos)
        bag_f1 = multiset_f1(ref_bag, cand_bag)
        table_f1 = 0.6 * pos_f1 + 0.4 * bag_f1

    # Lists
    ref_lists = extract_list_items(reference)
    cand_lists = extract_list_items(candidate)
    list_f1: Optional[float] = None
    if ref_lists or cand_lists:
        list_f1 = multiset_f1(ref_lists, cand_lists)

    # Links + Code
    ref_links = extract_links(reference)
    cand_links = extract_links(candidate)
    ref_code = extract_code_snippets(reference)
    cand_code = extract_code_snippets(candidate)
    link_code_f1: Optional[float] = None
    lc_parts: List[float] = []
    if ref_links or cand_links:
        lc_parts.append(multiset_f1(ref_links, cand_links))
    if ref_code or cand_code:
        lc_parts.append(multiset_f1(ref_code, cand_code))
    if lc_parts:
        link_code_f1 = sum(lc_parts) / len(lc_parts)

    # Weighted composite across active dimensions
    weights: List[Tuple[float, float]] = [(0.50, text_sim)]
    if heading_f1 is not None:
        weights.append((0.15, heading_f1))
    if table_f1 is not None:
        weights.append((0.20, table_f1))
    if list_f1 is not None:
        weights.append((0.075, list_f1))
    if link_code_f1 is not None:
        weights.append((0.075, link_code_f1))

    total_w = sum(w for w, _ in weights)
    composite = sum(w * v for w, v in weights) / total_w

    return {
        "composite_pct": round(composite * 100.0, 2),
        "text_similarity": round(text_sim, 4),
        "token_f1": round(tok_f1, 4),
        "sequence_ratio": round(seq_ratio, 4),
        "heading_f1": round(heading_f1, 4) if heading_f1 is not None else None,
        "table_f1": round(table_f1, 4) if table_f1 is not None else None,
        "list_f1": round(list_f1, 4) if list_f1 is not None else None,
        "link_code_f1": round(link_code_f1, 4) if link_code_f1 is not None else None,
        "details": {
            "ref_tokens": len(ref_tokens),
            "cand_tokens": len(cand_tokens),
            "ref_headings": len(ref_h),
            "cand_headings": len(cand_h),
            "ref_tables": len(ref_tables),
            "cand_tables": len(cand_tables),
            "ref_list_items": len(ref_lists),
            "cand_list_items": len(cand_lists),
            "ref_links": len(ref_links),
            "cand_links": len(cand_links),
            "ref_code": len(ref_code),
            "cand_code": len(cand_code),
        },
    }


def score_pdf_ground_truth(candidate: str, gt_entry: Dict[str, Any]) -> Dict[str, Any]:
    """Evaluate PDF table extraction & multi-column reading order against ground truth."""
    result: Dict[str, Any] = {}

    if "tables" in gt_entry:
        gt_tables: List[List[List[str]]] = gt_entry["tables"]
        cand_tables = extract_tables(candidate)
        gt_pos, gt_bag = _table_cell_tuples(gt_tables)
        cand_pos, cand_bag = _table_cell_tuples(cand_tables)

        pos_f1 = multiset_f1(gt_pos, cand_pos)
        bag_f1 = multiset_f1(gt_bag, cand_bag)

        # Check row/column shape accuracy
        shape_matches = 0
        for idx, gt_tbl in enumerate(gt_tables):
            if idx < len(cand_tables):
                gt_rows = len(gt_tbl)
                gt_cols = max((len(r) for r in gt_tbl), default=0)
                c_rows = len(cand_tables[idx])
                c_cols = max((len(r) for r in cand_tables[idx]), default=0)
                if gt_rows == c_rows and gt_cols == c_cols:
                    shape_matches += 1
        shape_acc = shape_matches / len(gt_tables) if gt_tables else 1.0

        # Fallback: also measure whether cell text at least appears anywhere in plain text
        cand_plain = strip_markdown_to_plain(candidate)
        text_recall = (
            sum(1 for cell in gt_bag if strip_markdown_to_plain(cell) in cand_plain) / len(gt_bag)
            if gt_bag
            else 1.0
        )
        table_accuracy_pct = round((0.5 * pos_f1 + 0.3 * bag_f1 + 0.2 * shape_acc) * 100.0, 2)
        result["pdf_table"] = {
            "table_accuracy_pct": table_accuracy_pct,
            "positional_cell_f1": round(pos_f1, 4),
            "content_cell_f1": round(bag_f1, 4),
            "shape_accuracy": round(shape_acc, 4),
            "plain_text_cell_recall": round(text_recall, 4),
            "expected_tables": len(gt_tables),
            "detected_tables": len(cand_tables),
        }

    if "reading_order_phrases" in gt_entry:
        phrases: List[str] = gt_entry["reading_order_phrases"]
        cand_norm = strip_markdown_to_plain(candidate)
        positions = [cand_norm.find(normalize_text(p)) for p in phrases]
        found = [(i, pos) for i, pos in enumerate(positions) if pos >= 0]
        recall = len(found) / len(phrases) if phrases else 1.0
        # Pairwise ordering accuracy among found phrases
        total_pairs = 0
        ordered_pairs = 0
        for a in range(len(found)):
            for b in range(a + 1, len(found)):
                total_pairs += 1
                if found[a][1] < found[b][1]:
                    ordered_pairs += 1
        order_acc = (ordered_pairs / total_pairs) if total_pairs > 0 else (1.0 if recall == 1.0 else 0.0)
        result["reading_order"] = {
            "reading_order_pct": round((0.5 * recall + 0.5 * order_acc) * 100.0, 2),
            "phrase_recall": round(recall, 4),
            "pairwise_order_accuracy": round(order_acc, 4),
            "found_phrases": len(found),
            "total_phrases": len(phrases),
        }

    return result


# ---------------------------------------------------------------------------
# CLI entry point
# ---------------------------------------------------------------------------


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Score candidate Markdown against golden reference and/or PDF ground truth.")
    parser.add_argument("--reference", type=Path, help="Path to golden reference Markdown file.")
    parser.add_argument("--candidate", type=Path, required=True, help="Path to candidate Markdown file.")
    parser.add_argument("--ground-truth", type=Path, help="Path to pdf_table_ground_truth.json.")
    parser.add_argument("--fixture", type=str, help="Fixture key in ground-truth JSON (e.g. pdf/sample_bordered_table.pdf).")
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    cand_text = args.candidate.read_text(encoding="utf-8")
    report: Dict[str, Any] = {}

    if args.reference is not None:
        ref_text = args.reference.read_text(encoding="utf-8")
        report["reference_score"] = score_markdown(ref_text, cand_text)

    if args.ground_truth is not None and args.fixture:
        gt_all = json.loads(args.ground_truth.read_text(encoding="utf-8"))
        if args.fixture in gt_all:
            report["ground_truth_score"] = score_pdf_ground_truth(cand_text, gt_all[args.fixture])

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        if "reference_score" in report:
            rs = report["reference_score"]
            print(
                f"Composite: {rs['composite_pct']:.2f}% | "
                f"Text: {rs['text_similarity']:.3f} | "
                f"Heading: {rs['heading_f1']} | "
                f"Table: {rs['table_f1']} | "
                f"List: {rs['list_f1']} | "
                f"Link/Code: {rs['link_code_f1']}"
            )
        if "ground_truth_score" in report:
            gts = report["ground_truth_score"]
            if "pdf_table" in gts:
                pt = gts["pdf_table"]
                print(
                    f"PDF Table Accuracy: {pt['table_accuracy_pct']:.2f}% "
                    f"(pos_f1={pt['positional_cell_f1']}, content_f1={pt['content_cell_f1']}, "
                    f"shape={pt['shape_accuracy']}, detected={pt['detected_tables']}/{pt['expected_tables']})"
                )
            if "reading_order" in gts:
                ro = gts["reading_order"]
                print(
                    f"PDF Reading Order: {ro['reading_order_pct']:.2f}% "
                    f"(recall={ro['phrase_recall']}, order={ro['pairwise_order_accuracy']})"
                )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
