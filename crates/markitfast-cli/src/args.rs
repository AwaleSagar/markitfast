//! A small `argparse`-compatible parser for the `markitdown` command line.
//!
//! It reproduces the observable behaviour of Python's `argparse` for the
//! options `markitdown` defines: unique-prefix abbreviations, `-oFILE` and
//! `--output=FILE` forms, clustered short flags, `--`, the mutually exclusive
//! `-d` / `--use-cu` group, and the exact error texts. Help, version and parse
//! errors are returned as data so the caller decides how to print them.
//!
//! markitfast adds opt-in options of its own after `markitdown`'s: `--ocr[=BACKEND]`,
//! `--ocr-language`, `--warn-scanned-pages`, `--fail-on-scanned-pages` and
//! `--email-details`.

/// Program name used in usage, version and error text.
pub const PROG: &str = "markitfast";

/// Backends accepted by `--ocr`; a bare `--ocr` means the first one.
pub const OCR_BACKENDS: &[&str] = &["tesseract", "builtin", "llm"];

/// Package version printed by `-v`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP_TEMPLATE: &str = include_str!("help.txt");

/// Which option an [`OptSpec`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "variants mirror the CLI option names"
)]
enum Id {
    Help,
    Version,
    Output,
    Extension,
    MimeType,
    Charset,
    UseDocintel,
    UseCu,
    Endpoint,
    CuEndpoint,
    CuAnalyzer,
    CuFileTypes,
    DocintelModelId,
    DocintelQueryFields,
    DocintelFeatures,
    UsePlugins,
    ListPlugins,
    KeepDataUris,
    Ocr,
    OcrLanguage,
    WarnScannedPages,
    FailOnScannedPages,
    EmailDetails,
}

struct OptSpec {
    id: Id,
    /// Option strings in declaration order, e.g. `["-d", "--use-docintel"]`.
    names: &'static [&'static str],
    takes_value: bool,
}

const OPTIONS: &[OptSpec] = &[
    OptSpec {
        id: Id::Help,
        names: &["-h", "--help"],
        takes_value: false,
    },
    OptSpec {
        id: Id::Version,
        names: &["-v", "--version"],
        takes_value: false,
    },
    OptSpec {
        id: Id::Output,
        names: &["-o", "--output"],
        takes_value: true,
    },
    OptSpec {
        id: Id::Extension,
        names: &["-x", "--extension"],
        takes_value: true,
    },
    OptSpec {
        id: Id::MimeType,
        names: &["-m", "--mime-type"],
        takes_value: true,
    },
    OptSpec {
        id: Id::Charset,
        names: &["-c", "--charset"],
        takes_value: true,
    },
    OptSpec {
        id: Id::UseDocintel,
        names: &["-d", "--use-docintel"],
        takes_value: false,
    },
    OptSpec {
        id: Id::UseCu,
        names: &["--use-cu", "--use-content-understanding"],
        takes_value: false,
    },
    OptSpec {
        id: Id::Endpoint,
        names: &["-e", "--endpoint"],
        takes_value: true,
    },
    OptSpec {
        id: Id::CuEndpoint,
        names: &["--cu-endpoint"],
        takes_value: true,
    },
    OptSpec {
        id: Id::CuAnalyzer,
        names: &["--cu-analyzer"],
        takes_value: true,
    },
    OptSpec {
        id: Id::CuFileTypes,
        names: &["--cu-file-types"],
        takes_value: true,
    },
    OptSpec {
        id: Id::DocintelModelId,
        names: &["--docintel-model-id"],
        takes_value: true,
    },
    OptSpec {
        id: Id::DocintelQueryFields,
        names: &["--docintel-query-fields"],
        takes_value: true,
    },
    OptSpec {
        id: Id::DocintelFeatures,
        names: &["--docintel-features"],
        takes_value: true,
    },
    OptSpec {
        id: Id::UsePlugins,
        names: &["-p", "--use-plugins"],
        takes_value: false,
    },
    OptSpec {
        id: Id::ListPlugins,
        names: &["--list-plugins"],
        takes_value: false,
    },
    OptSpec {
        id: Id::KeepDataUris,
        names: &["--keep-data-uris"],
        takes_value: false,
    },
    // markitfast additions. `--ocr` takes an optional value (see `apply_ocr`).
    OptSpec {
        id: Id::Ocr,
        names: &["--ocr"],
        takes_value: false,
    },
    OptSpec {
        id: Id::OcrLanguage,
        names: &["--ocr-language"],
        takes_value: true,
    },
    OptSpec {
        id: Id::WarnScannedPages,
        names: &["--warn-scanned-pages"],
        takes_value: false,
    },
    OptSpec {
        id: Id::FailOnScannedPages,
        names: &["--fail-on-scanned-pages"],
        takes_value: false,
    },
    OptSpec {
        id: Id::EmailDetails,
        names: &["--email-details"],
        takes_value: false,
    },
];

impl OptSpec {
    /// The `-d/--use-docintel` form `argparse` uses in error messages.
    fn display(&self) -> String {
        self.names.join("/")
    }
}

/// Parsed command-line values (before validation and normalisation).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    /// `-o/--output`.
    pub output: Option<String>,
    /// `-x/--extension`.
    pub extension: Option<String>,
    /// `-m/--mime-type`.
    pub mime_type: Option<String>,
    /// `-c/--charset`.
    pub charset: Option<String>,
    /// `-d/--use-docintel`.
    pub use_docintel: bool,
    /// `--use-cu/--use-content-understanding`.
    pub use_cu: bool,
    /// `-e/--endpoint`, defaulting to `MARKITDOWN_DOCINTEL_ENDPOINT` when non-empty.
    pub endpoint: Option<String>,
    /// `--cu-endpoint`, defaulting to `MARKITDOWN_CU_ENDPOINT` when non-empty.
    pub cu_endpoint: Option<String>,
    /// `--cu-analyzer`.
    pub cu_analyzer: Option<String>,
    /// `--cu-file-types`.
    pub cu_file_types: Option<String>,
    /// `--docintel-model-id`.
    pub docintel_model_id: Option<String>,
    /// `--docintel-query-fields`.
    pub docintel_query_fields: Option<String>,
    /// `--docintel-features`.
    pub docintel_features: Option<String>,
    /// `-p/--use-plugins`.
    pub use_plugins: bool,
    /// `--list-plugins`.
    pub list_plugins: bool,
    /// `--keep-data-uris`.
    pub keep_data_uris: bool,
    /// `--ocr[=BACKEND]`: the OCR backend for scanned PDF pages, if any.
    pub ocr: Option<String>,
    /// `--ocr-language`: the language hint for OCR.
    pub ocr_language: Option<String>,
    /// `--warn-scanned-pages`: report PDF pages without a text layer on standard error.
    pub warn_scanned_pages: bool,
    /// `--fail-on-scanned-pages`: like `--warn-scanned-pages`, then exit with status 1.
    pub fail_on_scanned_pages: bool,
    /// `--email-details`: add Cc, Bcc, date and attachment names to `.msg` output.
    pub email_details: bool,
    /// The optional positional `filename`.
    pub filename: Option<String>,
}

/// What the parser decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Run a conversion with these arguments.
    Run(Box<Args>),
    /// Print `text` to standard output and exit successfully (`-h`, `-v`).
    Print(String),
    /// Print `message` to standard error, preceded by the usage text, and exit with status 2.
    Error(String),
}

/// The full `--help` text.
pub fn help_text() -> String {
    HELP_TEMPLATE.replace("{prog}", PROG)
}

/// The usage block `argparse` prints before an error message (ends with a newline).
pub fn usage_text() -> String {
    let help = help_text();
    let usage = help
        .split_once("\n\nConvert various")
        .map_or(help.as_str(), |(usage, _)| usage);
    format!("{usage}\n")
}

/// Render a parse error exactly as `argparse` does (usage, then `prog: error: message`).
pub fn error_text(message: &str) -> String {
    format!("{}{PROG}: error: {message}\n", usage_text())
}

/// How a command-line token is classified, mirroring `argparse._parse_optional`.
enum Token<'a> {
    Positional,
    /// A recognised option plus an explicit `=value` or attached value, if any.
    Option(&'static OptSpec, &'a str, Option<String>),
    Unknown,
    Ambiguous(String),
}

fn find_exact(name: &str) -> Option<&'static OptSpec> {
    OPTIONS.iter().find(|spec| spec.names.contains(&name))
}

fn looks_like_negative_number(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    let mut parts = rest.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match frac {
        None => !int.is_empty() && digits(int),
        Some(frac) => digits(int) && !frac.is_empty() && digits(frac),
    }
}

fn classify(arg: &str) -> Token<'_> {
    if !arg.starts_with('-') {
        return Token::Positional;
    }
    if let Some(spec) = find_exact(arg) {
        return Token::Option(spec, arg, None);
    }
    if arg.len() == 1 {
        return Token::Positional;
    }
    if let Some((name, value)) = arg.split_once('=')
        && let Some(spec) = find_exact(name)
    {
        return Token::Option(spec, name, Some(value.to_owned()));
    }

    // Abbreviations and attached short values (`-oFILE`).
    let mut matches: Vec<(&'static OptSpec, &'static str, Option<String>)> = Vec::new();
    if arg.starts_with("--") {
        let (prefix, explicit) = match arg.split_once('=') {
            Some((p, v)) => (p, Some(v.to_owned())),
            None => (arg, None),
        };
        for spec in OPTIONS {
            for name in spec.names {
                if name.starts_with("--") && name.starts_with(prefix) {
                    matches.push((spec, name, explicit.clone()));
                }
            }
        }
    } else {
        let short: String = arg.chars().take(2).collect();
        let attached: String = arg.chars().skip(2).collect();
        for spec in OPTIONS {
            for name in spec.names {
                if *name == short {
                    matches.push((spec, name, Some(attached.clone())));
                } else if name.starts_with(arg) {
                    matches.push((spec, name, None));
                }
            }
        }
    }
    if matches.len() > 1 {
        let names: Vec<&str> = matches.iter().map(|(_, name, _)| *name).collect();
        return Token::Ambiguous(format!(
            "ambiguous option: {arg} could match {}",
            names.join(", ")
        ));
    }
    if let Some((spec, name, explicit)) = matches.into_iter().next() {
        return Token::Option(spec, name, explicit);
    }

    if looks_like_negative_number(arg) || arg.contains(' ') {
        return Token::Positional;
    }
    Token::Unknown
}

/// True when the token would be an argument value (`A` in `argparse`'s pattern).
fn is_value(arg: &str) -> bool {
    matches!(classify(arg), Token::Positional)
}

fn env_default(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn store(args: &mut Args, id: Id, value: String) {
    match id {
        Id::Output => args.output = Some(value),
        Id::Extension => args.extension = Some(value),
        Id::MimeType => args.mime_type = Some(value),
        Id::Charset => args.charset = Some(value),
        Id::Endpoint => args.endpoint = Some(value),
        Id::CuEndpoint => args.cu_endpoint = Some(value),
        Id::CuAnalyzer => args.cu_analyzer = Some(value),
        Id::CuFileTypes => args.cu_file_types = Some(value),
        Id::DocintelModelId => args.docintel_model_id = Some(value),
        Id::DocintelQueryFields => args.docintel_query_fields = Some(value),
        Id::DocintelFeatures => args.docintel_features = Some(value),
        Id::OcrLanguage => args.ocr_language = Some(value),
        _ => {}
    }
}

fn set_flag(args: &mut Args, id: Id) {
    match id {
        Id::UseDocintel => args.use_docintel = true,
        Id::UseCu => args.use_cu = true,
        Id::UsePlugins => args.use_plugins = true,
        Id::ListPlugins => args.list_plugins = true,
        Id::KeepDataUris => args.keep_data_uris = true,
        Id::WarnScannedPages => args.warn_scanned_pages = true,
        Id::FailOnScannedPages => args.fail_on_scanned_pages = true,
        Id::EmailDetails => args.email_details = true,
        _ => {}
    }
}

/// Parse `argv` (without the program name). Environment defaults are read here, as `argparse` does.
pub fn parse<I: IntoIterator<Item = String>>(argv: I) -> Parsed {
    let argv: Vec<String> = argv.into_iter().collect();
    let mut args = Args {
        endpoint: env_default("MARKITDOWN_DOCINTEL_ENDPOINT"),
        cu_endpoint: env_default("MARKITDOWN_CU_ENDPOINT"),
        ..Args::default()
    };
    let mut extras: Vec<String> = Vec::new();
    let mut seen_group: Option<&'static OptSpec> = None;
    let mut i = 0;
    let mut only_positionals = false;

    while i < argv.len() {
        let Some(arg) = argv.get(i) else { break };
        i += 1;
        if only_positionals {
            push_positional(&mut args, &mut extras, arg);
            continue;
        }
        if arg == "--" {
            only_positionals = true;
            continue;
        }
        match classify(arg) {
            Token::Positional => push_positional(&mut args, &mut extras, arg),
            Token::Unknown => extras.push(arg.clone()),
            Token::Ambiguous(message) => return Parsed::Error(message),
            Token::Option(spec, name, explicit) => {
                if let Some(result) = apply_option(
                    &mut args,
                    spec,
                    name,
                    explicit,
                    &argv,
                    &mut i,
                    &mut seen_group,
                ) {
                    return result;
                }
            }
        }
    }

    if !extras.is_empty() {
        // `--ocr paddle x.pdf` takes `paddle` as the filename and
        // `x.pdf --ocr paddle` leaves it over; either would blame something
        // other than the mistyped backend.
        if let Some(word) = mistyped_backend(&argv) {
            return Parsed::Error(invalid_backend(word));
        }
        return Parsed::Error(format!("unrecognized arguments: {}", extras.join(" ")));
    }
    Parsed::Run(Box::new(args))
}

/// A word that directly follows a bare `--ocr` and reads like a backend name
/// rather than a path (no dot, separator or scheme).
fn mistyped_backend(argv: &[String]) -> Option<&str> {
    argv.iter()
        .zip(argv.iter().skip(1))
        .take_while(|(flag, _)| *flag != "--")
        .find(|(flag, word)| {
            find_exact(flag).is_some_and(|s| s.id == Id::Ocr)
                && !word.is_empty()
                && word.chars().all(|c| c.is_ascii_alphanumeric())
                && !OCR_BACKENDS.contains(&word.as_str())
        })
        .map(|(_, word)| word.as_str())
}

fn invalid_backend(value: &str) -> String {
    let choices: Vec<String> = OCR_BACKENDS.iter().map(|c| format!("'{c}'")).collect();
    format!(
        "argument --ocr: invalid choice: '{value}' (choose from {})",
        choices.join(", ")
    )
}

fn push_positional(args: &mut Args, extras: &mut Vec<String>, arg: &str) {
    if args.filename.is_none() {
        args.filename = Some(arg.to_owned());
    } else {
        extras.push(arg.to_owned());
    }
}

/// Apply one recognised option, consuming a value or clustered short flags.
/// Returns `Some` when parsing must stop.
fn apply_option(
    args: &mut Args,
    mut spec: &'static OptSpec,
    mut name: &str,
    mut explicit: Option<String>,
    argv: &[String],
    i: &mut usize,
    seen_group: &mut Option<&'static OptSpec>,
) -> Option<Parsed> {
    loop {
        if matches!(spec.id, Id::UseDocintel | Id::UseCu) {
            match seen_group {
                Some(prev) if prev.id != spec.id => {
                    return Some(Parsed::Error(format!(
                        "argument {}: not allowed with argument {}",
                        spec.display(),
                        prev.display()
                    )));
                }
                _ => *seen_group = Some(spec),
            }
        }

        if spec.id == Id::Ocr {
            return apply_ocr(args, explicit, argv, i);
        }

        if spec.takes_value {
            let value = match explicit.take() {
                Some(value) => value,
                None => match argv.get(*i) {
                    Some(next) if is_value(next) => {
                        *i += 1;
                        next.clone()
                    }
                    _ => {
                        return Some(Parsed::Error(format!(
                            "argument {}: expected one argument",
                            spec.display()
                        )));
                    }
                },
            };
            store(args, spec.id, value);
            return None;
        }

        match spec.id {
            Id::Help => return Some(Parsed::Print(help_text())),
            Id::Version => return Some(Parsed::Print(format!("{PROG} {VERSION}\n"))),
            id => set_flag(args, id),
        }

        let rest = explicit.take().filter(|r| !r.is_empty())?;
        // A flag with an attached value: either more clustered short flags or an error.
        let is_short = name.len() == 2 && !name.starts_with("--");
        let next_short = rest.chars().next().map(|c| format!("-{c}"));
        if is_short && let Some(next_spec) = next_short.as_deref().and_then(find_exact) {
            let tail: String = rest.chars().skip(1).collect();
            spec = next_spec;
            name = next_spec.names.first().copied().unwrap_or("");
            explicit = (!tail.is_empty()).then(|| tail.trim_start_matches('=').to_owned());
            continue;
        }
        // `argparse` reports the unconsumed text and abandons the cluster.
        return Some(Parsed::Error(format!(
            "argument {}: ignored explicit argument '{rest}'",
            spec.display()
        )));
    }
}

/// `--ocr` behaves like `argparse`'s `nargs="?"` with `const="tesseract"`, except
/// that a following token is only consumed when it names a backend, so
/// `--ocr scan.pdf` keeps `scan.pdf` as the filename.
fn apply_ocr(
    args: &mut Args,
    explicit: Option<String>,
    argv: &[String],
    i: &mut usize,
) -> Option<Parsed> {
    let value = match explicit {
        Some(value) => value,
        None => match argv.get(*i) {
            Some(next) if OCR_BACKENDS.contains(&next.as_str()) => {
                *i += 1;
                next.clone()
            }
            _ => OCR_BACKENDS
                .first()
                .copied()
                .unwrap_or("tesseract")
                .to_owned(),
        },
    };
    if !OCR_BACKENDS.contains(&value.as_str()) {
        return Some(Parsed::Error(invalid_backend(&value)));
    }
    args.ocr = Some(value);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Parsed {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    fn parsed(args: &[&str]) -> Args {
        match run(args) {
            Parsed::Run(a) => *a,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn short_and_attached_values() {
        let a = parsed(&["-ofile.md", "-x", "csv", "--mime-type=text/csv", "in.csv"]);
        assert_eq!(a.output.as_deref(), Some("file.md"));
        assert_eq!(a.extension.as_deref(), Some("csv"));
        assert_eq!(a.mime_type.as_deref(), Some("text/csv"));
        assert_eq!(a.filename.as_deref(), Some("in.csv"));
    }

    #[test]
    fn clustered_flags_and_abbreviations() {
        let a = parsed(&["-dp", "-e", "https://x", "--keep", "f.pdf"]);
        assert!(a.use_docintel && a.use_plugins && a.keep_data_uris);
        assert_eq!(a.endpoint.as_deref(), Some("https://x"));
    }

    #[test]
    fn cluster_with_value_taking_flag() {
        let a = parsed(&["-pxcsv"]);
        assert!(a.use_plugins);
        assert_eq!(a.extension.as_deref(), Some("csv"));
    }

    #[test]
    fn mutually_exclusive_group_message() {
        let Parsed::Error(msg) = run(&["--use-cu", "-d"]) else {
            panic!("expected error")
        };
        assert_eq!(
            msg,
            "argument -d/--use-docintel: not allowed with argument --use-cu/--use-content-understanding"
        );
    }

    #[test]
    fn unrecognized_and_extra_positionals() {
        let Parsed::Error(msg) = run(&["a.csv", "--foobar", "b.csv"]) else {
            panic!("expected error")
        };
        assert_eq!(msg, "unrecognized arguments: --foobar b.csv");
    }

    #[test]
    fn missing_value_and_ambiguity() {
        assert_eq!(
            run(&["-o"]),
            Parsed::Error("argument -o/--output: expected one argument".into())
        );
        assert_eq!(
            run(&["-o", "-d"]),
            Parsed::Error("argument -o/--output: expected one argument".into())
        );
        let Parsed::Error(msg) = run(&["--use"]) else {
            panic!("expected error")
        };
        assert!(msg.starts_with("ambiguous option: --use could match --use-docintel"));
    }

    #[test]
    fn double_dash_and_negative_numbers() {
        let a = parsed(&["--", "-weird.csv"]);
        assert_eq!(a.filename.as_deref(), Some("-weird.csv"));
        let a = parsed(&["-5"]);
        assert_eq!(a.filename.as_deref(), Some("-5"));
        let a = parsed(&["-"]);
        assert_eq!(a.filename.as_deref(), Some("-"));
    }

    #[test]
    fn version_stops_before_later_errors() {
        assert_eq!(
            run(&["--version", "--foobar"]),
            Parsed::Print(format!("{PROG} {VERSION}\n"))
        );
    }

    #[test]
    fn ocr_takes_an_optional_backend() {
        let a = parsed(&["--ocr", "scan.pdf"]);
        assert_eq!(a.ocr.as_deref(), Some("tesseract"));
        assert_eq!(a.filename.as_deref(), Some("scan.pdf"));
        let a = parsed(&["scan.pdf", "--ocr", "llm"]);
        assert_eq!(a.ocr.as_deref(), Some("llm"));
        let a = parsed(&["--ocr=builtin", "scan.pdf"]);
        assert_eq!(a.ocr.as_deref(), Some("builtin"));
        let a = parsed(&["--ocr=tesseract", "--ocr-language", "deu", "scan.pdf"]);
        assert_eq!(a.ocr.as_deref(), Some("tesseract"));
        assert_eq!(a.ocr_language.as_deref(), Some("deu"));
        assert_eq!(a.filename.as_deref(), Some("scan.pdf"));
        assert_eq!(parsed(&["x.pdf"]).ocr, None);
        assert_eq!(
            run(&["--ocr=paddle", "x.pdf"]),
            Parsed::Error(
                "argument --ocr: invalid choice: 'paddle' (choose from 'tesseract', 'builtin', 'llm')".into()
            )
        );
    }

    #[test]
    fn mistyped_ocr_backend_is_not_blamed_on_the_input() {
        for argv in [
            ["--ocr", "Tesseract", "scan.pdf"],
            ["--ocr", "paddle", "scan.pdf"],
        ] {
            let Parsed::Error(msg) = run(&argv) else {
                panic!("expected error")
            };
            assert!(
                msg.starts_with(&format!("argument --ocr: invalid choice: '{}'", argv[1])),
                "{msg}"
            );
        }
        // The typo is named when the input comes before `--ocr` too.
        for argv in [
            ["scan.pdf", "--ocr", "paddle"],
            ["scan.pdf", "--ocr", "Tesseract"],
        ] {
            let Parsed::Error(msg) = run(&argv) else {
                panic!("expected error")
            };
            assert!(
                msg.starts_with(&format!("argument --ocr: invalid choice: '{}'", argv[2])),
                "{msg}"
            );
        }
        // After `--`, `--ocr` is not an option.
        assert_eq!(
            run(&["--", "--ocr", "paddle"]),
            Parsed::Error("unrecognized arguments: paddle".into())
        );
        // A path after `--ocr` is still the input, so the extra one is reported.
        assert_eq!(
            run(&["--ocr", "a.pdf", "b.pdf"]),
            Parsed::Error("unrecognized arguments: b.pdf".into())
        );
        // A lone word is still a filename.
        assert_eq!(
            parsed(&["--ocr", "README"]).filename.as_deref(),
            Some("README")
        );
    }

    #[test]
    fn scanned_page_flags() {
        let a = parsed(&["--warn-scanned-pages", "x.pdf"]);
        assert!(a.warn_scanned_pages && !a.fail_on_scanned_pages);
        let a = parsed(&["--fail-on", "x.pdf"]);
        assert!(a.fail_on_scanned_pages);
    }

    #[test]
    fn explicit_value_on_flag_is_an_error() {
        assert_eq!(
            run(&["--keep-data-uris=x"]),
            Parsed::Error("argument --keep-data-uris: ignored explicit argument 'x'".into())
        );
    }
}
