# Release readiness

**13 December 2026 · Compatibility and quality checks remain open.**
The [roadmap](PLAN.md) defines the targets. The [board](BOARD.md) records
milestones. Use the [mapping](MAPPING_PLAN.md) for upstream symbols and
paths. Its checkout snapshot predates the converter merges.

## Verification on macOS arm64

| Check | Observed result |
|---|---|
| Rust default, all features, core without defaults | 241, 244 and 180 passed respectively. No ignored tests. |
| Rust toolchain and quality | Rust 1.89 workspace check with all features, rustfmt, Clippy and rustdoc passed. |
| Python 3.12 | 40 tests passed in each of the editable and clean wheel environments. The installed MCP wheel passed stdio, HTTP and SSE tests. |
| Native CLI | Loopback HTTP metadata, error and size checks passed. The optional plugin bridge discovered Microsoft's sample plugin and converted its RTF fixture. |
| Benchmark tests | Five scorer checks and seven comparison tests passed. |
| Integrity | Five guard tests passed. All 70 pinned files and the Microsoft license verified. |
| Compatibility | 1,350 of 1,366 passed. One live speech test failed. Fourteen Windows cases and one LLM case were skipped. |

The first integration run passed 1,127 cases. The improved result still
fails the [locked gate](../tests/upstream/README.md). The speech service
returned four of the five spoken numbers on the WAV fixture. An independent
run of the original MarkItDown v0.1.10 source in the same environment
returned `1 2 3 4` for all three public fixtures (WAV, MP3 and M4A).
The locked check still counts that case as a failure. The macOS candidate
wheel SHA-256 was `165b6e0cad889f95f9350c5d5a6308bbf5c479256d2b93686ed8ebcc9ff39261`.

The Linux
[upstream job](https://github.com/AwaleSagar/markitfast/actions/runs/49050063288)
at `e73609b` recorded 1,305 passes and 61 skips. Its separate
[standard CI](https://github.com/AwaleSagar/markitfast/actions/runs/49050063430)
passed all six jobs. Native Windows Rust tests do not cover the Windows
Python cases.

## Remaining work

1. **Compatibility.** Recheck live transcription as the speech service changes. Collect native Windows and POSIX results
   on the same revision, and run the LLM case with approved credentials.
   Keep every skip, failure and platform-specific result visible. The
   reference includes mutually exclusive platform conditions. A single
   host cannot meet the current strict gate. Preserve its verdict.
2. **Parser hardening.** Review hostile-input coverage per parser and run
   longer fuzz campaigns. [Two stable-Rust fuzz targets](../fuzz/README.md)
   completed 50,000 iterations each without a crash. No memory sanitizer
   was enabled. Both lockfiles passed `cargo audit` with maintenance warnings
   for `fxhash`, `paste` and `ttf-parser`. `cargo deny check` passed.
3. **Quality and performance.** Resolve the six misses in the
   [benchmark report](../benchmarks/REPORT.md). Review metadata, PDF layout
   and path-dependent ZIP headings against real documents. Expand the
   licensed corpus toward 500 files per format. Evaluate scanned pages,
   Docling and anydoc separately. Retain exact matches, errors and memory
   measurements alongside timing ratios.
4. **Distribution.** Repeat the package checks below on macOS, Windows
   and Linux, including ARM. Validate the [migration examples](MIGRATION.md)
   and third-party notices from installed packages. Obtain independent
   sign-off on the same commit and explicit approval before publishing.

## Reproduce the checks

Follow the [project checks](../AGENTS.md) and the [locked environment
setup](../tests/upstream/README.md). Run the guard and full suite from
the repository root in the dedicated Python 3.12 environment.

```sh
python -IB tests/upstream/test_guard.py
python -I tests/upstream/check.py
```

Record the commit, platform, interpreter, candidate hash, full output and
exit status. The harness builds its own wheel and exercises the Python CLI.
Use `cargo test --locked --all-features` for the optional native CLI paths.
Compare individual case IDs before merging. Keep worker drafts in their
own worktrees and preserve the protected tests, inventory and workflow.

In a clean checkout with maturin installed, verify local artifacts without
publishing. Use a fresh wheel output directory for each build.

```sh
cargo package --locked --workspace --exclude markitfast-py
maturin build --locked --release --manifest-path crates/markitfast-py/Cargo.toml -o target/wheels
python -I scripts/check_dist.py target/package/*.crate target/wheels/*.whl
```

Install the wheel in an isolated environment for the [batch stress
test](../benchmarks/README.md#batch-stress-test). On macOS with 29 normal
fixtures and the Rust PDF backend, 10,000 conversions took 0.70 seconds
with 37.8 MiB peak RSS. A separate 100,000-conversion run took 6.67 seconds.
RSS reached 35.0 MiB at the first 10,000-document sample and remained
there through the last sample. All titles and Markdown digests matched
the warmup results. This measures repeatability on the fixture set.
