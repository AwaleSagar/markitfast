# Finishing markitfast

**12 December 2026 · Phase 4 is in progress.** Start from local `main`.
The [roadmap](PLAN.md) defines release criteria. The [board](BOARD.md) records
results. Use the [mapping](MAPPING_PLAN.md) for upstream symbols and paths.
Its worktree snapshot predates the converter merges.

## Starting point

| Check on macOS arm64 | Result |
|---|---|
| Rust default / all features / core without defaults | 238 / 240 / 178 passed |
| Python 3.12, editable and clean wheel | 35 passed in each environment |
| Benchmark harness and comparison tests | 5 and 7 passed |
| Upstream integrity | 5 guard tests passed. The pinned suite collected all 1,366 distinct cases. |
| Upstream compatibility | **Incomplete.** 1,127 passed, 218 failed, 5 errors, 16 skipped. |

The reference is [MarkItDown v0.1.10](../benchmarks/REFERENCE.md). The
compatibility run exercises a fresh wheel, including its Python CLI.
The Rust executable needs separate tests. The integration includes the
speed audit, CLI and Python port, HTML optimization, and fixes for mixed
Python/Rust archive accounting, input buffering, and timeout overflow.

## Work in order

1. **Reproduce the baseline.** Use a fresh checkout and the [locked setup](../tests/upstream/README.md).
   Record the commit, OS, Rust and Python versions, wheel hash, and full log.
   Keep the reference checkout, tests, case inventory, guards and workflow
   unchanged. Compare failing case IDs after each change. A stable count can
   conceal a regression.
2. **Fix decoding and source dispatch (P4-1 and P4-2).** Compare the four
   failing CLI vectors and the 15 module vector failures with the pinned
   reference. Start with Shift-JIS CSV. Cover stdin with and without hints,
   empty input, local paths, file and data URIs, and HTTP responses. Test
   the native binary and Python CLI for Markdown bytes, exit codes, stdout
   and stderr separately. Resolve native plugin and URL behavior while
   keeping the default Rust build free of Python, subprocesses and C libraries.
3. **Restore converter behavior (P4-2).** Work through the table below.
   For each group, separate differences visible to callers from test failures
   tied to upstream internals. Add focused project tests for the actual
   behavior. Keep every incompatible case visible, including tests that
   require a Python implementation detail. Never fake a dependency or a
   successful conversion to satisfy a test.
4. **Verify compatibility (P4-3).** Run both commands below on each integrated
   commit. The 16 observed skips cover 14 Windows cases, one ExifTool case
   and one LLM case. Schedule equivalent runs on Windows and POSIX and use
   approved service credentials only in a controlled environment. Keep every
   individual result. The current single-host check cannot pass mutually
   exclusive platform tests. Document cross-platform evidence by case and
   commit. Leave the strict gate red while any required result is unresolved.
5. **Harden the parsers (P5).** Extend malformed and oversized input tests
   across all formats. Include nested Office archives, damaged ZIP members,
   large responses, PDF limits, timeouts and fallback paths. Fuzz detection
   and each parser with a saved seed corpus. Run `cargo audit`, `cargo deny`,
   Rust 1.85 checks and a default dependency-tree review. Process at least
   10,000 documents and record peak RSS, memory growth, errors and panics.
   Resolve unexplained growth and crashes before benchmarking.
6. **Measure quality and speed (P6).** Use the [benchmark guide](../benchmarks/README.md)
   on the same machine for both implementations. Expand the licensed corpus
   toward 500 files per format. Separate cold CLI and warm Python results,
   failures, coverage, memory and exact output. Require at least 95% quality
   and 10× speed per format, rising to 20× for DOCX, PPTX and XLSX. Compare
   PDF table cells and reading order with ground truth, including scanned
   pages separately. Record comparisons with the other tools in the roadmap.
7. **Prepare a release candidate (P7).** Implement the MCP server, write
   `docs/MIGRATION.md`, and update the examples and release notes with measured
   results. Dry-run crate packaging and test wheels and binaries on Linux,
   macOS and Windows, including ARM. Verify third-party notices in the
   distributions. Have an independent reviewer repeat the gates on the same
   commit. Publish only after sign-off and explicit release approval.

### Converter backlog

| Area | Failures | First behavior to check |
|---|---:|---|
| DOCX, PPTX, XLSX | 48 + 34 + 22 | Image hooks, fragment order, style mapping and repair budgets |
| Outlook MSG | 41 | ANSI terminators, code pages and message metadata |
| PDF | 18 plus 5 setup errors | Page cleanup, table output, fallback limits and the missing `open_pdf` interface |
| YouTube | 18 | Video ID recognition, metadata and transcripts |
| RSS, HTML, EPUB | 9 + 3 + 1 | Line breaks, relative URLs, deep nesting and chapter output |
| Other module tests | 5 | Notebook titles, transcription and LLM options |

### Verification and merge procedure

Run the [project checks](../AGENTS.md) and the Python tests with the current
wheel installed. In the separate Python 3.12 environment prepared by the
[upstream guide](../tests/upstream/README.md), run both checks from the root.

```sh
python -IB tests/upstream/test_guard.py
python -I tests/upstream/check.py
```

Use at most two implementation workers on separate branches created from
the same integrated commit. Give each a distinct set of files. One integrator
owns shared registries, manifests and the board. Inspect `git worktree list`
and `git status --short` before merging. Merge committed tips in an isolated
checkout, compare the protected paths with the pinned baseline, and repeat
the checks above. Advance local `main` with `git merge --ff-only` after
review. Preserve any worker drafts until their owners commit them. Keep
development integration and release approval separate.
