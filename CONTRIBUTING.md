# Contributing to markitfast

Check the [roadmap](docs/PLAN.md) and [delivery board](docs/BOARD.md) before
starting a converter. Comment on the issue so others can see who is working
on it. Discuss large changes, new dependencies, and public APIs in an issue
before implementation.

## Report a problem

For a conversion bug, include the command or API call, the version or commit,
the input type, and the expected and actual Markdown. A small, shareable
document that reproduces the problem is especially helpful. Remove private
data first.

**Security issues** such as a crash, hang, or uncontrolled memory use should
go through [private security reporting](https://github.com/AwaleSagar/markitfast/security/advisories/new).
Keep sensitive details out of public issues.

## Setup

Use stable Rust 1.85 or later. To contribute from a fork, substitute your
fork’s URL in the clone command. The [toolchain file](rust-toolchain.toml) selects rustfmt and Clippy.

```sh
git clone https://github.com/AwaleSagar/markitfast.git
cd markitfast
git switch -c fix/csv-escaping
cargo test --locked
cargo run --locked -- tests/fixtures/people.csv
```

The default workspace build covers the Rust library and CLI. For Python
changes, follow the [virtual environment setup](docs/USAGE.md#python).
The workspace-wide Clippy command also checks the bindings.

## Where to make a change

| Task | Start here |
|---|---|
| Add or fix a converter | [Converter modules](crates/markitfast-core/src/converters) and [registration](crates/markitfast-core/src/lib.rs) |
| Change detection or input hints | [Detection](crates/markitfast-core/src/detect.rs) and [StreamInfo](crates/markitfast-core/src/converter.rs) |
| Change archive handling or limits | [Archive reader](crates/markitfast-core/src/archive.rs) and [limits](crates/markitfast-core/src/limits.rs) |
| Change Markdown rendering | [Shared writer](crates/markitfast-core/src/markdown.rs) |
| Change the CLI | [CLI entry point](crates/markitfast-cli/src/main.rs) |
| Change the Python API | [Python wrapper](crates/markitfast-py/python/markitfast/__init__.py) and [PyO3 bindings](crates/markitfast-py/src/lib.rs) |
| Add a regression test | [Integration tests](crates/markitfast-core/tests) and [fixtures](tests/fixtures) |

## Add a converter

1. Read the [upstream behavior](docs/COMPATIBILITY_SPEC.md) for the format.
   Use [CSV](crates/markitfast-core/src/converters/csv.rs) as a small example.
2. Implement `Converter` in the core. Follow the [code style guide](CODE_STYLE.md)
   and respect the shared limits, including for nested conversions.
3. Export the converter in `converters/mod.rs`. Register it in
   `MarkItFast::with_options` before the generic fallback. Keep
   `PlainTextConverter` last.
4. Test normal, empty, and malformed input. Add a small redistributable
   fixture, record its license, and test automatic detection as well as
   explicit hints. Keep the original upstream tests and expected outputs intact.
5. Update the [format list](README.md#supported-formats) and [roadmap](docs/PLAN.md).
   Explain new dependencies or any deliberate compatibility differences in the PR.

## Run the checks

Run from the repository root before opening a pull request.

```sh
cargo fmt --all
cargo clippy --locked --all-targets --workspace -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core
```

For a focused test, run `cargo test --locked -p markitfast-core csv_escapes_pipes`.
For feature changes, also run `cargo test --locked --no-default-features`.

For Python changes, activate your virtual environment, rebuild, and check
the result from the repository root.

```sh
maturin develop --locked --manifest-path crates/markitfast-py/Cargo.toml
python -c "from markitfast import MarkItDown; r = MarkItDown().convert('tests/fixtures/people.csv'); assert r.markdown.startswith('| name | city |')"
```

For performance changes, include a [benchmark](benchmarks/README.md) with the
input, build profile, and timing method. For compatibility changes, compare
the output, title, and errors against the [pinned reference](benchmarks/REFERENCE.md).

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/) with a short,
lowercase, imperative summary and no trailing period.

```text
fix(core): preserve escaped pipes in CSV cells
test(py): cover binary streams with an extension hint
docs: explain how to build the CLI from source
```

Types include `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `ci`, `build`,
and `chore`. Use `core`, `cli`, `py`, `ci`, or `docs` for the optional scope.
For a breaking change, add `!` before the colon and explain the impact in a
`BREAKING CHANGE:` footer.

## Pull requests

- Keep each PR focused on one change. The project squash-merges PRs, so use
  the commit format above for the title.
- Fill out the [PR template](.github/pull_request_template.md). Describe the
  change, the reason, the checks you ran, and any public API changes.
- Wait for maintainer review and the Linux, macOS, Windows, minimum Rust
  version, documentation, and Python checks.

## Using AI tools

AI assistance is welcome. Understand, review, and test the changes you submit.
Disclose meaningful contributions to design, code, tests, or documentation
in the PR and include an `Assisted-by:` or `Co-authored-by:` commit trailer
identifying the tool. Routine spell-checks, short completions, and explanations
need no disclosure. Coding agents follow [AGENTS.md](AGENTS.md).

## License and conduct

Contributions use the project's [MIT license](LICENSE). Keep compatible
third-party copyright and license notices, including Microsoft's notice
for code derived from MarkItDown.

Assume good faith and keep feedback constructive. Maintainers may remove
harassment or personal attacks and block users who engage in them.
