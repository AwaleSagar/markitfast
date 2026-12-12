//! Command line, with the same flags as the `markitdown` CLI.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use markitfast_core::{MarkItFast, StreamInfo};

#[derive(Parser)]
#[command(name = "markitfast", version, about = "Convert documents to Markdown")]
struct Cli {
    /// File to convert. Reads standard input if omitted.
    filename: Option<PathBuf>,

    /// Write the output to this file instead of standard output.
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,

    /// Extension hint for standard input, e.g. "csv" or ".pdf".
    #[arg(short = 'x', long)]
    extension: Option<String>,
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let md = MarkItFast::new();
    let result = match &cli.filename {
        Some(path) => md.convert_file(path)?,
        None => {
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes)?;
            let info = cli
                .extension
                .as_deref()
                .map(StreamInfo::with_extension)
                .unwrap_or_default();
            md.convert_bytes(&bytes, &info)?
        }
    };

    match &cli.output {
        Some(path) => std::fs::write(path, &result.markdown)?,
        None => std::io::stdout().write_all(result.markdown.as_bytes())?,
    }
    Ok(())
}

#[expect(
    clippy::print_stderr,
    reason = "a command-line tool reports errors on standard error"
)]
fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("markitfast: {e}");
            ExitCode::FAILURE
        }
    }
}
