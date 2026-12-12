# Contributing to markitfast

Thanks for helping! markitfast is a fast Rust rewrite of
[MarkItDown](https://github.com/microsoft/markitdown). This guide covers how to set up,
make a change and get it merged.

## Ways to help

- **Port a converter.** The order and status are in [docs/PLAN.md](docs/PLAN.md) and
  the roadmap in the [README](README.md#roadmap). Comment on the issue first so two
  people don't port the same format.
- **Report a bug.** Open an issue with the input file (or a minimal version of it),
  the command you ran, what you got and what you expected.
- **Compare against markitdown.** Files where our output differs from markitdown's are
  very useful bug reports.
- **Benchmarks and test documents.** Real-world files that are freely shareable help
  most.

For anything large, such as a new public API or a new dependency, open an issue to
discuss it before writing the code.

## Setup

You need:

- Rust (stable). `rust-toolchain.toml` makes `rustup` install the right components.
  The minimum supported version is **1.85**.
- For the Python package only: Python 3.10+ and `pip install maturin`.

```sh
git clone https://github.com/AwaleSagar/markitfast
cd markitfast
cargo test
cargo run -- tests/fixtures/people.csv
```

## Making a change

1. Fork the repo and create a branch from `main`:
   `git switch -c feat/json-converter`.
2. Make your change. Follow [CODE_STYLE.md](CODE_STYLE.md).
3. Add or update tests. New converters need tests for a normal, an empty and a
   malformed file.
4. Run the checks CI runs:

   ```sh
   cargo fmt --all
   cargo clippy --locked --all-targets --workspace -- -D warnings
   cargo test --locked
   RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p markitfast-core
   ```

5. Commit using the format below and open a pull request.

## Commit messages

We use [Conventional Commits](https://www.conventionalcommits.org/):

```text
<type>(<scope>): <summary in the imperative, lowercase, no period>

<optional body: what and why, wrapped at 72 columns>

<optional trailers>
```

- **Types:** `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `ci`, `build`, `chore`.
- **Scopes:** `core`, `cli`, `py`, `ci`, `docs`.
- Breaking changes: add `!` after the type (`feat(core)!: ...`) and a
  `BREAKING CHANGE:` line in the body.

Examples:

```text
feat(core): add JSON converter
fix(cli): read stdin when no file is given
perf(core): stream CSV rows instead of buffering the whole table
```

## Pull requests

- Keep each pull request to one logical change. Small PRs get reviewed faster.
- Fill in the PR template: what changed, why, and how you tested it.
- CI must pass on Linux, macOS and Windows, on the minimum Rust version, and for the
  Python package.
- A maintainer reviews every PR. Expect questions; they're about the code, not you.
- We squash-merge, so the PR title becomes the commit message. Write it in
  Conventional Commits form.

## Using AI tools

AI coding assistants are welcome. You remain responsible for what you submit.

- **Understand it.** Don't submit code you can't explain or defend in review.
- **Test it.** Run the full checks above yourself. Don't rely on the tool's word.
- **Disclose it.** If AI wrote a meaningful part of a change (a function, tests, docs,
  or the approach), say so in the PR description and add a trailer to the commit:

  ```text
  Assisted-by: Claude Code (Claude Opus 5.5)
  ```

  `Co-authored-by:` trailers that tools add automatically are fine too. You don't need
  to disclose spell-checking, autocomplete of a few tokens, or asking AI to explain code.
- **Keep it focused.** Trim AI output to what the change needs: no padding of
  descriptions, no unrelated refactors, no tests that don't test anything.

Agents working in this repository follow [AGENTS.md](AGENTS.md).

## Licence

markitfast is MIT licensed. By contributing, you agree that your contribution is licensed
under the same terms. If you copy code from another project, it must have a compatible
licence and you must keep its copyright notice. That includes markitdown (MIT, © Microsoft).

## Code of conduct

Be kind and assume good faith. Harassment or personal attacks aren't tolerated;
maintainers may remove comments, close issues or block users to keep discussions
constructive.

## Security issues

Please don't open a public issue for a security problem, such as a file that crashes or
hangs the converter or uses unbounded memory. Report it privately through
[GitHub security advisories](https://github.com/AwaleSagar/markitfast/security/advisories/new).
