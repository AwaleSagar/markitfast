//! Command line, with the same flags, output and exit codes as the `markitdown` CLI.
//!
//! Known gaps against `markitdown` 0.1.10 (see `docs/USAGE.md`):
//! - Python plugin flags require the python-plugins feature and a configured
//!   interpreter with the markitfast wheel installed to access entry points.
//! - Document Intelligence and Content Understanding calls need the `llm`
//!   Cargo feature; without it the conversion fails with a feature error.
//! - `http:` and `https:` sources require the http feature.
//! - `--ocr` requires the ocr feature (and `--ocr=llm` the llm feature
//!   too); `--ocr=builtin` requires the ocr-builtin feature.
//! - Uncaught conversion errors print `markitfast: <message>` on standard error
//!   with exit status 1 instead of a Python traceback.

mod args;
#[cfg(feature = "http")]
mod http;
mod options;

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::process::ExitCode;

use args::{Args, PROG, Parsed};
use markitfast_core::{ConversionOptions, Error, MarkItFast, StreamInfo, WarningKind};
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
        Self::Failed(match value {
            // The library's label for input with no extension, which would
            // otherwise read as a format called "unknown".
            Error::UnsupportedFormat(label) if label == "unknown" => {
                "unsupported format: the file type was not recognized; \
                 if you know it, pass -x/--extension (for example -x pdf)"
                    .to_owned()
            }
            error => error.to_string(),
        })
    }
}

impl From<std::io::Error> for RunError {
    fn from(value: std::io::Error) -> Self {
        Self::Failed(value.to_string())
    }
}

#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "--list-plugins prints to standard output and warnings go to standard error"
)]
fn run(args: &Args) -> Result<ExitCode, RunError> {
    let hints = options::parse_hints(args)?;

    #[cfg(feature = "python-plugins")]
    if (args.use_plugins || args.list_plugins)
        && let Some(python) = std::env::var_os("MARKITFAST_PLUGIN_PYTHON")
    {
        if !std::path::Path::new(&python).is_absolute() {
            return Err(RunError::Failed(
                "MARKITFAST_PLUGIN_PYTHON must be an absolute path".into(),
            ));
        }
        // Preserve stdin, output and plugin discovery in the chosen environment.
        let status = std::process::Command::new(python)
            .args(["-I", "-m", "markitfast"])
            .args(std::env::args_os().skip(1))
            .status()?;
        return Ok(ExitCode::from(
            status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1),
        ));
    }
    if args.list_plugins {
        // Same text as markitdown with no `markitdown.plugin` entry points installed.
        println!("Installed MarkItDown 3rd-party Plugins:\n");
        println!("  * No 3rd-party plugins installed.");
        println!("\nFind plugins by searching for the hashtag #markitdown-plugin on GitHub.\n");
        return Ok(ExitCode::SUCCESS);
    }

    let service = options::parse_service(args)?;
    let mut conversion = ConversionOptions::default()
        .with_keep_data_uris(args.keep_data_uris)
        .with_email_details(args.email_details)
        .with_warn_on_scanned_pages(args.warn_scanned_pages || args.fail_on_scanned_pages);
    if let Some(language) = args.ocr_language.as_deref() {
        conversion = conversion.with_language(language);
    }
    let mut md = options::build_converter(conversion, args.ocr.as_deref())
        .map_err(|e| ocr_setup_error(args.ocr.as_deref(), e))?;
    let service = options::register_service(&mut md, service);

    let result = match args.filename.as_deref() {
        None => {
            let info = hints.to_stream_info().unwrap_or_default();
            md.convert_reader(std::io::stdin().lock(), &info)
                .map_err(RunError::from)
        }
        Some(source) => convert_source(&md, source, &hints),
    };
    // Checked first: offline output must not pass for the service's.
    if let Some(flag) = service.unavailable_flag() {
        return Err(RunError::Failed(format!(
            "{flag} requires the 'llm' feature to be enabled"
        )));
    }
    let result = result?;

    for warning in &result.warnings {
        eprintln!("{PROG}: warning: {warning}");
    }
    if args.fail_on_scanned_pages
        && result
            .warnings
            .iter()
            .any(|w| w.kind == WarningKind::ScannedPage)
    {
        eprintln!("{PROG}: error: scanned pages without a text layer (--fail-on-scanned-pages)");
        return Ok(ExitCode::FAILURE);
    }

    write_output(args, &result.markdown)?;
    Ok(ExitCode::SUCCESS)
}

/// A missing feature found while setting up `--ocr` is the flag's fault: the
/// library's wording names a `.pdf` format, whatever the input is.
fn ocr_setup_error(backend: Option<&str>, error: Error) -> RunError {
    match (backend, error) {
        (Some(backend), Error::FeatureDisabled { feature, .. }) => RunError::Failed(format!(
            "--ocr={backend} requires the '{feature}' feature to be enabled"
        )),
        (_, error) => error.into(),
    }
}

/// `MarkItDown.convert(source)`: URI schemes first, otherwise a local path.
fn convert_source(
    md: &MarkItFast,
    source: &str,
    hints: &Hints,
) -> Result<markitfast_core::DocumentConverterResult, RunError> {
    let overlay = hints.to_stream_info().unwrap_or_default();
    // URI schemes are case-insensitive.
    let scheme = source
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let scheme = scheme.as_deref();
    if scheme == Some("data") {
        let (bytes, mut info) = options::decode_data_uri(source)?;
        info = info.copy_and_update(&overlay);
        return Ok(md.convert_bytes(&bytes, &info)?);
    }
    if matches!(scheme, Some("http" | "https")) {
        #[cfg(feature = "http")]
        return http::convert(md, source, &overlay);
        #[cfg(not(feature = "http"))]
        return Err(RunError::Failed(
            "network sources require the http feature".into(),
        ));
    }
    let path = if scheme == Some("file") {
        options::file_uri_to_path(source)?
    } else {
        source.to_owned()
    };

    let max = md.options().max_input_bytes;
    let file = File::open(&path).map_err(|e| file_error("read", &path, &e))?;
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
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| file_error("read", &path, &e))?;
    if bytes.len() > max {
        return Err(Error::InputTooLarge { limit: max }.into());
    }
    let info = StreamInfo::from_path(std::path::Path::new(&path)).copy_and_update(&overlay);
    Ok(md.convert_bytes(&bytes, &info)?)
}

/// An I/O failure on a local file: the OS message alone does not say which one.
fn file_error(action: &str, path: &str, error: &std::io::Error) -> RunError {
    RunError::Failed(format!("cannot {action} '{path}': {error}"))
}

/// `_handle_output`: UTF-8 file without an added newline, or `print()` to stdout.
fn write_output(args: &Args, markdown: &str) -> Result<(), RunError> {
    if let Some(path) = args.output.as_deref().filter(|p| !p.is_empty()) {
        std::fs::write(path, markdown.as_bytes()).map_err(|e| file_error("write", path, &e))?;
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
