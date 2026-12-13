# Benchmarking markitfast

Run these commands from the repository root on Linux or macOS. The runner
uses Python 3 and the Unix `resource` module. The repository includes
[MarkItDown v0.1.10 outputs](golden/fixtures) and a [timing baseline](baseline_markitdown.json).
You can compare against both without installing MarkItDown.

## Check one document

Build the release binary, convert the sample DOCX, and compare the result
with the Markdown captured from MarkItDown.

```sh
cargo build --release --locked --bin markitfast
target/release/markitfast tests/fixtures/docx/sample.docx -o target/sample-docx.md
python3 benchmarks/score.py \
    --reference benchmarks/golden/fixtures/docx/sample.docx.md \
    --candidate target/sample-docx.md
```

The composite score measures text, headings, tables, lists, links, and code.
Even a score of 100% can hide formatting differences. For a byte comparison,
run `diff -u benchmarks/golden/fixtures/docx/sample.docx.md target/sample-docx.md`.
Run `python3 benchmarks/test_harness.py` to check the scorer itself.

## Compare the release CLI

Each timed run starts a new process. The runner includes normal fixtures and
any available corpus files. Offline CLI runs exclude YouTube, audio, Wikipedia,
and Bing search results.

**This command replaces [REPORT.md](REPORT.md) and writes `benchmarks/latest_report.json`.**
Use a separate checkout when you need to keep an earlier report.

```sh
python3 benchmarks/bench.py --compare --markitfast-bin target/release/markitfast
```

Check the number of successful conversions and inspect errors in the JSON
before quoting speedups. To include repeated Python calls, follow the
[Python setup](../docs/USAGE.md#python) and add `--markitfast-python .venv/bin/python`
to the command. Inspect `markitfast_cli` and `markitfast_py` separately in
the JSON. Startup time affects the CLI measurement.

The checked-in timings reflect the reference machine. For a performance
claim, measure both tools on the same hardware with the same inputs.

## Optional corpus and reference setup

| Task | Command | Effect |
|---|---|---|
| Download the [open corpus](corpus_manifest.json) | `python3 benchmarks/fetch_corpus.py` | Stores files under `/tmp/markitfast-corpus` and checks SHA-256 hashes. |
| Verify cached files offline | `python3 benchmarks/fetch_corpus.py --verify-only` | Reports missing or changed files. |
| Install the [pinned reference](REFERENCE.md) | `./benchmarks/setup_reference.sh` | Creates a separate Python environment and upstream checkout under `/tmp`. |
| Recapture the baseline | `python3 benchmarks/bench.py --capture-baseline` | Requires the reference environment. Rewrites golden outputs, metadata, baseline timings, and the report. |
| Regenerate synthetic inputs | `/tmp/markitfast-ref-venv/bin/python benchmarks/generate_fixtures.py` | Rewrites generated fixtures and PDF expectations. |

Only regenerate inputs or recapture the baseline when deliberately updating
the reference data. Review those changes separately from converter fixes.

### Measure both tools on the same machine

Use a disposable checkout for this sequence. It downloads the corpus and
replaces the reference outputs and timings. Save the baseline report before
running the comparison if you want both Markdown reports.

```sh
# 1. Set up pinned MarkItDown v0.1.10 outside the repo
./benchmarks/setup_reference.sh

# 2. Download the same inputs for both tools
/tmp/markitfast-ref-venv/bin/python benchmarks/fetch_corpus.py

# 3. Capture the local reference timings
/tmp/markitfast-ref-venv/bin/python benchmarks/bench.py --capture-baseline

# 4. Build markitfast in release mode and compare against pinned MarkItDown
cargo build --release --locked --bin markitfast
/tmp/markitfast-ref-venv/bin/python benchmarks/bench.py --compare \
    --markitfast-bin target/release/markitfast
```

## Check PDF tables

The [PDF expectations](pdf_table_ground_truth.json) record table cells and
reading order independently of MarkItDown. To see how the reference itself
scores, use its saved output as the candidate. Substitute your converter’s
Markdown for the same PDF when evaluating a change.

```sh
python3 benchmarks/score.py \
    --candidate benchmarks/golden/fixtures/pdf/sample_mixed_prose_table.pdf.md \
    --ground-truth benchmarks/pdf_table_ground_truth.json \
    --fixture pdf/sample_mixed_prose_table.pdf
```

## Notes on Redistribution & Licensing

- `tests/fixtures/` and `benchmarks/golden/fixtures/` contain **only** original
  synthetic MIT-licensed files and their golden Markdown outputs.
- Keep third-party corpus downloads outside Git. The [manifest](corpus_manifest.json)
  records their URLs, licenses, and hashes. See the [fixture notice](../tests/fixtures/NOTICE.md)
  for the synthetic inputs.

## Batch stress test

Run the installed release wheel on Linux or macOS from the repository root.

```sh
python -I benchmarks/stress.py --count 10000 --interval 1000
```

The script warms the native parsers once, then cycles through every normal
fixture in one process. It checks the title and Markdown digest on every
conversion. An exception or changed result stops the run. The JSON includes
live RSS samples, growth since warmup and peak process RSS in bytes. Use
`--count 100000 --interval 10000` to check longer-term memory growth.
This measures stability on repeated inputs. Use the comparison harness for
speed and output quality.
