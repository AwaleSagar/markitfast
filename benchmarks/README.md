# markitfast Benchmarks & Quality Harness

Reproducible benchmark suite, golden reference outputs, and quality scorer comparing
`markitfast` against pinned Microsoft MarkItDown `v0.1.10`.

## Files

| Path | Purpose |
|---|---|
| `benchmarks/REFERENCE.md` | Exact pinned `markitdown[all]==0.1.10` version, commit SHA, locked deps, MIT license notice |
| `benchmarks/setup_reference.sh` | Reproducibly recreates `/tmp/markitfast-ref-venv` and `/tmp/markitfast-upstream-markitdown` outside git |
| `benchmarks/generate_fixtures.py` | Deterministic generator for all synthetic MIT fixtures under `tests/fixtures/` + `pdf_table_ground_truth.json` |
| `benchmarks/corpus_manifest.json` | Curated real-world open-licensed corpus manifest with SHA-256 digests and licenses |
| `benchmarks/fetch_corpus.py` | Downloads and SHA-256 verifies the real-world corpus into `/tmp/markitfast-corpus` |
| `benchmarks/pdf_table_ground_truth.json` | Exact ground-truth cell matrices & multi-column reading order for synthetic PDFs |
| `benchmarks/golden/` | Pinned MarkItDown `v0.1.10` golden Markdown outputs + metadata for all synthetic fixtures |
| `benchmarks/baseline_markitdown.json` | Pinned MarkItDown warm-Python + cold-CLI latency, peak RSS, and PDF ground-truth baseline |
| `benchmarks/score.py` | Reproducible Markdown quality scorer (text, headings, tables, lists, links/code, PDF table cell F1) |
| `benchmarks/bench.py` | Matched-condition benchmark runner (`--capture-baseline` and `--compare`) |
| `benchmarks/REPORT.md` | Human-readable benchmark & quality report |

## Quick Start

```sh
# 1. Set up pinned MarkItDown v0.1.10 outside the repo
./benchmarks/setup_reference.sh

# 2. (Optional) Regenerate deterministic synthetic fixtures
/tmp/markitfast-ref-venv/bin/python benchmarks/generate_fixtures.py

# 3. (Optional) Fetch & SHA-256 verify the real-world open-licensed corpus
/tmp/markitfast-ref-venv/bin/python benchmarks/fetch_corpus.py

# 4. Build markitfast in release mode and compare against pinned MarkItDown
cargo build --release --locked -p markitfast-cli
/tmp/markitfast-ref-venv/bin/python benchmarks/bench.py --compare \
    --markitfast-bin target/release/markitfast

# 5. Score a single Markdown file against its golden or PDF ground truth
python3 benchmarks/score.py \
    --reference benchmarks/golden/fixtures/docx/sample.docx.md \
    --candidate out.md
python3 benchmarks/score.py \
    --candidate out.md \
    --ground-truth benchmarks/pdf_table_ground_truth.json \
    --fixture pdf/sample_mixed_prose_table.pdf
```

## Notes on Redistribution & Licensing

- `tests/fixtures/` and `benchmarks/golden/fixtures/` contain **only** original
  synthetic MIT-licensed files and their golden Markdown outputs.
- Real-world third-party corpus documents (IETF RFCs, arXiv papers, Palmer Penguins,
  upstream MarkItDown MIT samples) are downloaded on demand to `/tmp/markitfast-corpus`
  and never committed to git; only their URLs, licenses, SHA-256 hashes, and aggregate
  benchmark metrics are tracked in `benchmarks/corpus_manifest.json` and
  `benchmarks/baseline_markitdown.json`.
