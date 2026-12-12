# Code Style

How markitfast code is written. Most of it is enforced automatically: `rustfmt.toml`
sets formatting, `[workspace.lints]` in `Cargo.toml` and `clippy.toml` set lints, and CI
runs both with warnings treated as errors. If a tool and this document disagree, the
tool wins; please fix the document.

## Toolchain

| Setting | Value | Where |
|---|---|---|
| Edition | 2024 | `Cargo.toml` → `[workspace.package]` |
| Minimum Rust (MSRV) | 1.85 | `Cargo.toml` → `rust-version` |
| Toolchain | stable | `rust-toolchain.toml` |
| Formatting | Style Guide, 2024 style edition | `rustfmt.toml` |

Code must build on Rust 1.85. CI checks this. Raising the MSRV is a deliberate change,
called out in the PR.

## Formatting

Run `cargo fmt --all`. Don't format by hand or argue about formatting in review.

- 4-space indentation, 100-column lines, trailing commas in multi-line lists.
- `rustfmt.toml` sets `style_edition = "2024"`, so editor format-on-save matches CI.
  If your editor calls `rustfmt` directly, it picks this up from the file.
- Only stable rustfmt options are used, so no nightly toolchain is needed.
- `.editorconfig` covers non-Rust files: UTF-8, LF line endings, final newline.

## Lints

CI runs:

```sh
cargo clippy --locked --all-targets --workspace -- -D warnings
```

Because of `-D warnings`, a lint set to `warn` fails CI just like `deny`.

| Lint | Level | Rule |
|---|---|---|
| `unsafe_code` | deny | No `unsafe`. |
| `missing_docs` | warn | Every public item has a `///` doc comment. |
| `clippy::unwrap_used` | deny | No `.unwrap()` outside tests. |
| `clippy::expect_used`, `clippy::panic` | warn | Return an error instead. |
| `clippy::indexing_slicing` | warn | Use `.get(i)` instead of `x[i]`, which panics on bad input. |
| `clippy::dbg_macro`, `todo`, `unimplemented` | deny | No debugging leftovers or placeholders. |
| `clippy::print_stdout`, `print_stderr` | warn | Library code doesn't print. The CLI writes through `std::io`. |
| `clippy::allow_attributes` | warn | Silence lints with `#[expect]`, not `#[allow]`. |
| `clippy::uninlined_format_args` | warn | `format!("{name}")`, not `format!("{}", name)`. |
| `clippy::cast_possible_truncation` | warn | Use `try_from` for narrowing casts. |
| `clippy::all` | warn | All default clippy lints. |

`clippy.toml` lets tests unwrap, expect, panic, index and print.

### Silencing a lint

Use `#[expect]` with a reason, on the smallest item possible:

```rust
#[expect(
    clippy::print_stderr,
    reason = "a command-line tool reports errors on standard error"
)]
fn main() -> ExitCode {
```

`#[expect]` warns once the lint no longer fires, so stale suppressions get removed.

## Naming

Follow the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/naming.html).

| Item | Convention | Example |
|---|---|---|
| Crates (package names) | `kebab-case` | `markitfast-core` |
| Modules, functions, variables | `snake_case` | `plain_text`, `convert_bytes` |
| Types, traits | `PascalCase` | `CsvConverter`, `StreamInfo` |
| Constants | `SCREAMING_SNAKE_CASE` | `TEXT_EXTENSIONS` |
| Converters | `<Format>Converter` in `converters/<format>.rs` | `DocxConverter` in `docx.rs` |

- Constructors: `new()` for the default, `with_*()` for variants (`with_options`, `with_extension`).
- Conversions: `from_*` for constructors that convert, `to_*` for expensive conversions,
  `as_*` for cheap views, `into_*` for ones that consume `self`.
- No `get_` prefix on getters.
- Keep MarkItDown's names where users see them (`DocumentConverterResult`, `convert_stream`),
  even if Rust style alone would pick another name.

## Errors

- The library has one error type, `markitfast_core::Error` (in `lib.rs`), built with
  `thiserror`. Add a variant for each new kind of failure; don't use a catch-all string
  where a variant would let callers react.
- Error messages are lowercase with no trailing period: `"unsupported format: {0}"`.
- Propagate with `?`. Use `map_err` to add context when you convert foreign errors.
- `anyhow` is fine in binaries and tests, not in `markitfast-core`.

## Untrusted input

Every converter parses files that may be broken or hostile. Treat that as the normal case.

- Check sizes against `ConversionOptions` (`max_input_bytes`, `max_unpacked_bytes`,
  `max_nesting_depth`) before allocating or unpacking.
- Never trust a length the file declares. Cap it first.
- Malformed input returns `Error::Conversion`, never a panic. Add a test with broken input
  for every converter.
- No recursion without a depth limit (ZIP in ZIP, nested HTML, nested tables).

## Documentation

- Every crate and public module starts with a `//!` comment saying what it does.
- Every public item has a `///` comment. Start with one sentence of summary.
- Add `# Errors` to public functions that return `Result` when the reasons aren't obvious.
- Use intra-doc links (``[`ConversionOptions`]``). Broken links fail the docs build.
- Comments explain *why*, not *what* the code plainly does.

## Module layout

Order items within a file the same way:

1. `//!` module doc
2. `use` statements (rustfmt sorts them)
3. constants
4. types
5. inherent `impl` blocks
6. trait `impl` blocks
7. `#[cfg(test)] mod tests` at the bottom

Keep one converter per file. Shared helpers for converters go in `converters/mod.rs`.

## Testing

- Unit tests go in `#[cfg(test)] mod tests` at the bottom of the file.
- Tests that run a whole conversion go in `crates/markitfast-core/tests/`, using
  sample files from `tests/fixtures/`.
- Name tests after the behaviour they check: `csv_escapes_pipes`, not `test2`.
- Prefer `assert_eq!` on the full output to `assert!(output.contains(...))`.
- Each converter needs tests for: a normal file, an empty file, and a malformed file.

## Performance

Speed is a goal of the project, so:

- Take `&[u8]` / `&str` and borrow where you can. Don't clone input data.
- Build output in one `String` with `push_str`. Use `String::with_capacity` when the
  size is roughly known.
- Stream through large inputs instead of loading everything into a DOM, where the
  format allows it.
- Back performance claims with a benchmark against markitdown.

## Python package

Code in `crates/markitfast-py/python/` follows PEP 8. Keep the public API identical to
`markitdown`'s: same class names, method names, arguments and result attributes.

## Commit messages

[Conventional Commits](https://www.conventionalcommits.org/). See
[CONTRIBUTING.md](CONTRIBUTING.md#commit-messages).
