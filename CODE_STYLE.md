# Code style

Use stable Rust, edition 2024. Support Rust 1.85 and call out any proposed
minimum version change in the pull request. See [contributing](CONTRIBUTING.md#run-the-checks)
for the full set of checks.

## Formatting and lints

Run `cargo fmt --all`. [rustfmt.toml](rustfmt.toml) selects the 2024 style,
four-space indentation by default, and a 100-column width. Follow
[.editorconfig](.editorconfig) for other files. Use UTF-8, LF, and a final newline.

[Workspace lints](Cargo.toml) and [Clippy settings](clippy.toml) are authoritative.
CI treats warnings as errors. Update this guide if it disagrees with the tools.

- Never use `unsafe`, `dbg!`, `todo!`, and `unimplemented!`.
- Keep library code free of panics and printing. Use `.get(i)` for checked
  indexing. Tests can index, print, panic, and use `unwrap` and `expect`.
- Use inline format arguments such as `format!("{name}")`. Use `try_from`
  for narrowing conversions.
- For an unavoidable lint, put `#[expect(..., reason = "...")]` on the smallest
  relevant item. Never use `#[allow]`. An unused expectation produces a warning.

```rust
#[expect(clippy::print_stderr, reason = "the CLI reports errors to stderr")]
fn report_error(error: &str) {
    eprintln!("{error}");
}
```

## Errors and untrusted input

Use [`markitfast_core::Error`](crates/markitfast-core/src/lib.rs) for library
errors. Add a `thiserror` variant when a caller can handle a failure separately.
Use `?` to propagate errors and `map_err` to add context. Keep messages lowercase
with no trailing period. Reserve `anyhow` for binaries and tests.

Treat file contents and declared sizes as untrusted.

- Check `max_input_bytes`, `max_unpacked_bytes`, and `max_nesting_depth`
  in `ConversionOptions` before reading, allocating, unpacking, or recursing.
- Enforce [archive budgets](docs/USAGE.md#input-limits) across nested files.
  Bound recursion in other formats too, including nested HTML and tables.
- Return a typed error for invalid input. Use `Error::Conversion` for
  conversion failures without a more specific variant.

## Naming and layout

Follow the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/naming.html).
Keep MarkItDown names where users depend on them, including
`DocumentConverterResult` and `convert_stream`.

| Item | Convention | Example |
|---|---|---|
| Cargo packages | `kebab-case` | `markitfast-core` |
| Modules, functions, variables | `snake_case` | `plain_text`, `convert_bytes` |
| Types and traits | `PascalCase` | `StreamInfo` |
| Constants | `SCREAMING_SNAKE_CASE` | `TEXT_EXTENSIONS` |
| Converters | `<Format>Converter` in `converters/<format>.rs` | `DocxConverter` in `docx.rs` |

Use `new` for defaults and `with_*` for alternatives. Use `from_*` for
converting constructors, `as_*` for cheap views, `to_*` for expensive
conversions, and `into_*` when consuming `self`. Omit `get_` on getters.

Start each file with module documentation, then imports, constants, types,
inherent implementations, trait implementations, and unit tests. Keep one
converter per file and shared converter helpers in `converters/mod.rs`.

For [Python code](crates/markitfast-py/python), follow PEP 8 and preserve the
[upstream class names, arguments, and result attributes](docs/COMPATIBILITY_SPEC.md#python-api).

## Documentation and tests

- Start crates and public modules with `//!`. Document each public item with
  `///` and a one-sentence summary. Add a `# Errors` section when callers
  need to know why an operation can fail.
- Use intra-doc links such as ``[`ConversionOptions`]``. Explain design
  choices and assumptions in comments.
- Put unit tests in `#[cfg(test)] mod tests`. Put full conversions in the
  [integration suite](crates/markitfast-core/tests) using [fixtures](tests/fixtures).
- Cover normal, empty, and malformed inputs for each converter. Name tests
  after the behavior, such as `csv_escapes_pipes`. Prefer `assert_eq!` on
  the entire output when the expected Markdown is stable.

## Performance

Borrow input as `&[u8]` or `&str` and avoid cloning it. Stream large inputs
when the format allows. Build output with `String::push_str` and reserve
capacity only when you have a bounded estimate. Support speed claims with
a [benchmark against MarkItDown](benchmarks/README.md).
