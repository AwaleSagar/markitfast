//! Command line, with the same flags, output and exit codes as the `markitdown` CLI.
//!
//! Known gaps against `markitdown` 0.1.10 (see `docs/USAGE.md`):
//! - `-p/--use-plugins` is accepted, but Python entry-point plugins cannot be
//!   loaded by a native binary, so no plugin is ever enabled and
//!   `--list-plugins` always reports none installed.
//! - Document Intelligence and Content Understanding calls need the `llm`
//!   Cargo feature; without it the conversion fails with a feature error.
//! - `http:` and `https:` sources are rejected (no network in the default build).
//! - Uncaught conversion errors print `markitfast: <message>` on standard error
//!   with exit status 1 instead of a Python traceback.

mod args;
mod options;

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::process::ExitCode;

use args::{Args, PROG, Parsed};
use markitfast_core::{ConversionOptions, Error, MarkItFast, StreamInfo};
use options::Hints;

/// Raised for `_exit_with_error`: message on standard output, status 1.
#[derive(Debug)]
struct Exit(String);

#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool reports on standard output and standard error"
)]
fn main() -> ExitCode {
    let argv = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned());
    let args = match args::parse(argv) {
        Parsed::Run(args) => *args,
        Parsed::Print(text) => {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        Parsed::Error(message) => {
            eprint!("{}", args::error_text(&message));
            return ExitCode::from(2);
        }
    };

    match run(&args) {
        Ok(code) => code,
        Err(RunError::Exit(Exit(message))) => {
            println!("{message}");
            ExitCode::FAILURE
        }
        Err(RunError::Failed(message)) => {
            eprintln!("{PROG}: {message}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug)]
enum RunError {
    /// `_exit_with_error`.
    Exit(Exit),
    /// An uncaught exception in the reference.
    Failed(String),
}

impl From<Exit> for RunError {
    fn from(value: Exit) -> Self {
        Self::Exit(value)
    }
}

impl From<Error> for RunError {
    fn from(value: Error) -> Self {
        Self::Failed(value.to_string())
    }
}

impl From<std::io::Error> for RunError {
    fn from(value: std::io::Error) -> Self {
        Self::Failed(value.to_string())
    }
}

#[expect(
    clippy::print_stdout,
    reason = "--list-plugins prints to standard output"
)]
fn run(args: &Args) -> Result<ExitCode, RunError> {
    let hints = options::parse_hints(args)?;

    if args.list_plugins {
        // Same text as markitdown with no `markitdown.plugin` entry points installed.
        println!("Installed MarkItDown 3rd-party Plugins:\n");
        println!("  * No 3rd-party plugins installed.");
        println!("\nFind plugins by searching for the hashtag #markitdown-plugin on GitHub.\n");
        return Ok(ExitCode::SUCCESS);
    }

    let service = options::parse_service(args)?;
    let mut md = MarkItFast::with_options(
        ConversionOptions::default().with_keep_data_uris(args.keep_data_uris),
    );
    options::register_service(&mut md, service);

    let result = match args.filename.as_deref() {
        None => {
            let info = hints.to_stream_info().unwrap_or_default();
            md.convert_reader(std::io::stdin().lock(), &info)?
        }
        Some(source) => convert_source(&md, source, &hints)?,
    };

    write_output(args, &result.markdown)?;
    Ok(ExitCode::SUCCESS)
}

/// `MarkItDown.convert(source)`: URI schemes first, otherwise a local path.
fn convert_source(
    md: &MarkItFast,
    source: &str,
    hints: &Hints,
) -> Result<markitfast_core::DocumentConverterResult, RunError> {
    let overlay = hints.to_stream_info().unwrap_or_default();
    if source.starts_with("data:") {
        let (bytes, mut info) = options::decode_data_uri(source)?;
        info = info.copy_and_update(&overlay);
        return Ok(md.convert_bytes(&bytes, &info)?);
    }
    if source.starts_with("http:") || source.starts_with("https:") {
        return Err(RunError::Failed(format!(
            "network sources are not supported by this build: {source}"
        )));
    }
    let path = if source.starts_with("file:") {
        options::file_uri_to_path(source)?
    } else {
        source.to_owned()
    };

    let max = md.options().max_input_bytes;
    let file = File::open(&path)?;
    let size_hint = file
        .metadata()
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    if size_hint.is_some_and(|len| len > u64::try_from(max).unwrap_or(u64::MAX)) {
        return Err(Error::InputTooLarge { limit: max }.into());
    }
    let capacity = size_hint.map_or(0, |len| usize::try_from(len).unwrap_or(0));
    let mut bytes = Vec::with_capacity(capacity);
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(Error::InputTooLarge { limit: max }.into());
    }
    let info = StreamInfo::from_path(std::path::Path::new(&path)).copy_and_update(&overlay);
    Ok(md.convert_bytes(&bytes, &info)?)
}

/// `_handle_output`: UTF-8 file without an added newline, or `print()` to stdout.
fn write_output(args: &Args, markdown: &str) -> Result<(), RunError> {
    if let Some(path) = args.output.as_deref().filter(|p| !p.is_empty()) {
        std::fs::write(path, markdown.as_bytes())?;
        return Ok(());
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let written = out
        .write_all(markdown.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush());
    match written {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}
