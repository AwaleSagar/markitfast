# AGENTS.md

Instructions for AI coding agents working on markitfast. Humans: see
[CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_STYLE.md](CODE_STYLE.md).
These rules apply to every agent. A user's direct instruction in chat overrides them.

## Project

markitfast is a Rust rewrite of Microsoft's MarkItDown: it converts documents
(PDF, DOCX, PPTX, XLSX, HTML, ...) to Markdown for LLMs. Goals, in order:
1. **Drop-in Python compatibility** with `markitdown` (`MarkItDown().convert(...)`).
2. **Speed**: at least 10× faster than markitdown on every format.
3. **Pure Rust by default**: no C libraries, Python or subprocesses in default features.

The porting plan and format order are in `docs/PLAN.md`.

## Layout

```
crates/markitfast-core/   library: Converter trait, detection, converters
  src/converter.rs        StreamInfo, ConversionOptions, DocumentConverterResult, Converter
  src/detect.rs           magic-byte format detection
  src/converters/         one file per format (csv.rs, plain_text.rs, ...)
  tests/                  integration tests
crates/markitfast-cli/    the `markitfast` binary (flags mirror `markitdown`)
crates/markitfast-py/     PyO3 bindings + python/markitfast (drop-in API)
tests/fixtures/           sample input documents
docs/PLAN.md              roadmap
```

## Commands

Run these before you say a task is done. All must pass.

```sh
cargo fmt --all                                            # format
cargo clippy --locked --all-targets --workspace -- -D warnings   # lint (warnings fail)
cargo test --locked                                        # tests
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core   # docs
```

Python package (only when you touch `crates/markitfast-py`):

```sh
cd crates/markitfast-py && maturin develop && \
  python -c "from markitfast import MarkItDown; print(MarkItDown().convert('../../tests/fixtures/people.csv'))"
```

Run one test: `cargo test -p markitfast-core <test_name>`.

## Toolchain

- Rust **2024 edition**, MSRV **1.89** (`rust-version` in `Cargo.toml`). Do not use
  features newer than 1.89 without raising `rust-version` and saying so.
- Stable toolchain only (`rust-toolchain.toml`). No nightly features or rustfmt options.

## Code rules

Full guide: [CODE_STYLE.md](CODE_STYLE.md). The ones agents break most often:

- **No panics in library code.** `unwrap()` is denied; `expect()`, `panic!` and
  slice indexing `x[i]` warn (and warnings fail CI). Return `crate::Error` instead.
  Tests may unwrap.
- **Silence a lint only with** `#[expect(lint, reason = "why")]`. Never `#[allow]`.
- **No `unsafe`.** `unsafe_code` is denied workspace-wide.
- **Document every public item** with `///` (`missing_docs` is on).
- **Format strings inline**: `format!("{name}")`, not `format!("{}", name)`.
- **Errors**: add variants to `Error` in `crates/markitfast-core/src/lib.rs`
  (via `thiserror`). Do not add `anyhow` to the library.
- **Untrusted input.** Every converter parses files from strangers. Respect
  `ConversionOptions` limits (`max_input_bytes`, `max_unpacked_bytes`,
  `max_nesting_depth`) and never allocate based on a size the file claims
  without checking it against a limit.

## Adding a converter

1. Create `crates/markitfast-core/src/converters/<format>.rs` with a unit struct
   implementing `Converter` (`accepts` + `convert`). Copy `csv.rs` as a template.
2. Export it in `converters/mod.rs` and register it in `MarkItFast::with_options`
   in `lib.rs`, **before** `PlainTextConverter`, which must stay last.
3. Put a small sample in `tests/fixtures/` and add tests in
   `crates/markitfast-core/tests/`, including malformed and empty input.
4. Match markitdown's Markdown output for the same file where practical.
5. Put heavy or non-Rust dependencies behind a Cargo feature (`pdf`, `audio`, `ocr`, `llm`).
6. Update the roadmap table in `README.md`.

## Dependencies

- Prefer well-maintained, pure-Rust crates with MIT or Apache-2.0 licences.
- Add versions to `[workspace.dependencies]` in the root `Cargo.toml`, then use
  `dep.workspace = true` in the crate.
- Explain any new dependency in the pull request. Do not add one for a few lines of code.

## Boundaries

- **Never** commit secrets, credentials, or files from outside the repo.
- **Never** copy code from markitdown or other projects without keeping its
  licence notice; markitdown is MIT, so a copied converter needs Microsoft's notice.
- **Do not** edit `LICENSE`, CI workflows or `rust-version` unless the task is about them.
- **Do not** change public API (`markitfast_core::*`, the CLI flags, the Python
  `MarkItDown` class) without saying so in the PR description.
- **Do not** add `CLAUDE.md`, `GEMINI.md`, `.cursorrules` or similar. This file is
  the single source; those tools read `AGENTS.md` directly or via config.

## Commits and pull requests

- [Conventional Commits](https://www.conventionalcommits.org/):
  `feat(core): add JSON converter`, `fix(cli): ...`, `docs: ...`, `test: ...`.
  Scopes: `core`, `cli`, `py`, `ci`, `docs`.
- One logical change per commit. Keep PRs small.
- Add an AI disclosure trailer to commits you write, e.g.
  `Assisted-by: <tool and model>` or `Co-authored-by: <agent> <email>`.
- PR description: what changed, why, how it was tested. Fill in the PR template.
