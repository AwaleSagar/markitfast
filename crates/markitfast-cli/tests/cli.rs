//! Black-box tests of the `markitfast` binary against the `markitdown` CLI contract.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers outside #[test] functions may panic"
)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("markitfast-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn command(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_markitfast"));
    cmd.args(args)
        .env_remove("MARKITFAST_PLUGIN_PYTHON")
        .env_remove("MARKITDOWN_DOCINTEL_ENDPOINT")
        .env_remove("MARKITDOWN_CU_ENDPOINT");
    cmd
}

fn run(args: &[&str]) -> Output {
    command(args).stdin(Stdio::null()).output().unwrap()
}

fn run_stdin(args: &[&str], input: &[u8]) -> Output {
    let mut child = command(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn err(o: &Output) -> String {
    String::from_utf8(o.stderr.clone()).unwrap()
}

const PEOPLE_MD: &str = "| name | city |\n| --- | --- |\n| Ada | London |\n| Linus | Helsinki |";

#[test]
fn version_prints_program_and_version() {
    for flag in ["-v", "--version"] {
        let o = run(&[flag]);
        assert_eq!(o.status.code(), Some(0));
        assert_eq!(
            out(&o),
            format!("markitfast {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(err(&o), "");
    }
}

#[test]
fn help_lists_every_option_and_docintel_charges() {
    let o = run(&["--help"]);
    assert_eq!(o.status.code(), Some(0));
    let text = out(&o);
    for needle in [
        "usage: SYNTAX:",
        "-o OUTPUT, --output OUTPUT",
        "-x EXTENSION, --extension EXTENSION",
        "-m MIME_TYPE, --mime-type MIME_TYPE",
        "-c CHARSET, --charset CHARSET",
        "-d, --use-docintel",
        "--use-cu, --use-content-understanding",
        "-e ENDPOINT, --endpoint ENDPOINT",
        "--cu-endpoint CU_ENDPOINT",
        "--cu-analyzer CU_ANALYZER",
        "--cu-file-types CU_FILE_TYPES",
        "--docintel-model-id DOCINTEL_MODEL_ID",
        "-p, --use-plugins",
        "--list-plugins",
        "--keep-data-uris",
        "--ocr [{tesseract,builtin,llm}]",
        "--ocr-language OCR_LANGUAGE",
        "--warn-scanned-pages",
        "--fail-on-scanned-pages",
        "--email-details",
    ] {
        assert!(text.contains(needle), "missing {needle:?}");
    }
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "barcodes, formulas, keyValuePairs, languages, ocrHighResolution, and styleFont",
        "incur additional charges",
        "No add-ons are enabled by default",
        "billable Document Intelligence queryFields add-on",
    ] {
        assert!(flat.contains(needle), "missing {needle:?}");
    }
    assert_eq!(out(&run(&["-h"])), text);
}

#[test]
fn file_errors_name_the_path() {
    let missing = scratch("no-such-dir").join("file.csv");
    let missing = missing.to_str().unwrap();
    let input = fixture("people.csv");
    let input = input.to_str().unwrap();
    let dir = fixture("");
    let dir = dir.to_str().unwrap();
    for (args, action, path) in [
        (vec![missing], "read", missing),
        (vec![dir], "read", dir),
        (vec![input, "-o", missing], "write", missing),
    ] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert_eq!(out(&o), "");
        let e = err(&o);
        let prefix = format!("markitfast: cannot {action} '{path}': ");
        assert!(e.starts_with(&prefix), "{e}");
    }
}

#[test]
fn invalid_flag_reports_usage_on_stderr_with_status_2() {
    let o = run(&["--foobar"]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(out(&o), "");
    let e = err(&o);
    assert!(e.starts_with("usage: SYNTAX:"));
    assert!(e.ends_with("markitfast: error: unrecognized arguments: --foobar\n"));
}

#[test]
fn missing_option_value_is_a_parse_error() {
    let o = run(&["-o"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).ends_with("markitfast: error: argument -o/--output: expected one argument\n"));
}

#[test]
fn docintel_and_cu_are_mutually_exclusive() {
    let o = run(&[
        "--use-cu",
        "--cu-endpoint",
        "https://fake",
        "--use-docintel",
        "-e",
        "https://fake-di",
        "fake.pdf",
    ]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains(
        "argument -d/--use-docintel: not allowed with argument --use-cu/--use-content-understanding"
    ));
}

#[test]
fn list_plugins_reports_none_and_exits_zero() {
    let o = run(&["--list-plugins"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(
        out(&o),
        "Installed MarkItDown 3rd-party Plugins:\n\n  * No 3rd-party plugins installed.\n\nFind plugins by searching for the hashtag #markitdown-plugin on GitHub.\n\n"
    );
}

#[test]
fn use_plugins_is_accepted() {
    let people = fixture("people.csv");
    let o = run(&["-p", people.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
}

#[test]
fn file_to_stdout_adds_one_newline_like_print() {
    let people = fixture("people.csv");
    let o = run(&[people.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
    assert_eq!(err(&o), "");
}

#[test]
fn output_file_has_exact_utf8_bytes_without_extra_newline() {
    let people = fixture("people.csv");
    let target = scratch("people.md");
    let _ = std::fs::remove_file(&target);
    let o = run(&["-o", target.to_str().unwrap(), people.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), "");
    assert_eq!(std::fs::read(&target).unwrap(), PEOPLE_MD.as_bytes());

    let unicode = scratch("unicode.csv");
    std::fs::write(&unicode, "name,city\nZoë,Köln\n").unwrap();
    let target = scratch("unicode.md");
    let o = run(&["-o", target.to_str().unwrap(), unicode.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(
        std::fs::read(&target).unwrap(),
        "| name | city |\n| --- | --- |\n| Zoë | Köln |".as_bytes()
    );
}

#[test]
fn empty_output_name_means_stdout() {
    let people = fixture("people.csv");
    let o = run(&["-o", "", people.to_str().unwrap()]);
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
}

#[test]
fn stdin_extension_hint_is_normalised() {
    let data = std::fs::read(fixture("people.csv")).unwrap();
    for hint in ["csv", ".csv", " CSV "] {
        let o = run_stdin(&["-x", hint], &data);
        assert_eq!(o.status.code(), Some(0), "{hint}");
        assert_eq!(out(&o), format!("{PEOPLE_MD}\n"), "{hint}");
    }
    // Without a hint the same bytes are plain text.
    let o = run_stdin(&[], &data);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), "name,city\nAda,London\nLinus,Helsinki\n\n");
}

#[test]
fn stdin_mime_and_charset_hints_apply() {
    let latin1 = b"name,city\nZo\xe9,K\xf6ln\n";
    let o = run_stdin(&["-m", "text/csv", "-c", "latin-1"], latin1);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "| name | city |\n| --- | --- |\n| Zoé | Köln |\n");
}

#[test]
fn hints_apply_to_files_too() {
    let latin1 = scratch("latin1.dat");
    std::fs::write(&latin1, b"name,city\nZo\xe9,K\xf6ln\n").unwrap();
    let path = latin1.to_str().unwrap();
    let o = run(&["-x", "csv", "-c", "ISO-8859-1", path]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "| name | city |\n| --- | --- |\n| Zoé | Köln |\n");
    let o = run(&["-m", "text/csv", "-c", "latin1", path]);
    assert_eq!(out(&o), "| name | city |\n| --- | --- |\n| Zoé | Köln |\n");
}

#[test]
fn invalid_hints_print_to_stdout_and_exit_one() {
    let people = fixture("people.csv");
    let p = people.to_str().unwrap();
    for (args, message) in [
        (vec!["-m", "text", p], "Invalid MIME type: text\n"),
        (vec!["-m", "a/b/c", p], "Invalid MIME type: a/b/c\n"),
        (
            vec!["-c", "no-such-codec", p],
            "Invalid charset: no-such-codec\n",
        ),
    ] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert_eq!(out(&o), message);
        assert_eq!(err(&o), "");
    }
    // Blank hints are ignored.
    let o = run(&["-x", " ", "-m", "", "-c", " ", p]);
    assert_eq!(o.status.code(), Some(0));
}

#[test]
fn keep_data_uris_controls_truncation() {
    let html = scratch("img.html");
    let uri = format!("data:image/png;base64,{}", "QUJD".repeat(40));
    std::fs::write(
        &html,
        format!("<html><body><img alt=\"x\" src=\"{uri}\"></body></html>"),
    )
    .unwrap();
    let path = html.to_str().unwrap();
    let truncated = out(&run(&[path]));
    assert!(
        truncated.contains("data:image/png;base64..."),
        "{truncated}"
    );
    assert!(!truncated.contains(&uri));
    let kept = out(&run(&["--keep-data-uris", path]));
    assert!(kept.contains(&uri), "{kept}");
}

#[test]
fn docintel_requires_endpoint_then_filename() {
    let o = run(&["-d", "fake.pdf"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        out(&o),
        "Document Intelligence Endpoint is required when using Document Intelligence. Pass -e/--endpoint or set MARKITDOWN_DOCINTEL_ENDPOINT.\n"
    );
    let o = run(&["-d", "-e", "https://fake-di"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        out(&o),
        "Filename is required when using Document Intelligence.\n"
    );
}

#[test]
fn docintel_endpoint_falls_back_to_environment() {
    let people = fixture("people.csv");
    let mut cmd = command(&["-d", people.to_str().unwrap()]);
    let o = cmd
        .env("MARKITDOWN_DOCINTEL_ENDPOINT", "https://from-env")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    // CSV is not a Document Intelligence type, so the offline converter handles it.
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
    // An empty variable counts as unset.
    let o = command(&["-d", people.to_str().unwrap()])
        .env("MARKITDOWN_DOCINTEL_ENDPOINT", "")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn docintel_flags_are_accepted_without_a_service_call() {
    let people = fixture("people.csv");
    let o = run(&[
        "--use-docintel",
        "--endpoint",
        "https://fake-di",
        "--docintel-model-id",
        "prebuilt-read",
        "--docintel-features",
        "none",
        "--docintel-query-fields",
        "Title,Author",
        people.to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
}

#[cfg(not(feature = "llm"))]
#[test]
fn cloud_flags_are_blamed_for_the_missing_feature() {
    let pdf = fixture("pdf/sample_prose.pdf");
    let pdf = pdf.to_str().unwrap();
    for (args, flag) in [
        (
            ["-d", "-e", "https://fake-di", pdf].as_slice(),
            "-d/--use-docintel",
        ),
        (
            ["--use-cu", "--cu-endpoint", "https://fake-cu", pdf].as_slice(),
            "--use-cu",
        ),
    ] {
        let o = run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert_eq!(out(&o), "");
        assert_eq!(
            err(&o),
            format!("markitfast: {flag} requires the 'llm' feature to be enabled\n")
        );
    }
}

#[test]
fn use_cu_requires_endpoint_and_valid_file_types() {
    let o = run(&["--use-cu", "fake.pdf"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("--cu-endpoint"));
    assert!(out(&o).contains("MARKITDOWN_CU_ENDPOINT"));

    for raw in ["nonsense", "pdf,nonsense"] {
        let o = run(&[
            "--use-content-understanding",
            "--cu-endpoint",
            "https://fake-cu",
            "--cu-file-types",
            raw,
            "unused.pdf",
        ]);
        assert_eq!(o.status.code(), Some(1));
        assert_eq!(out(&o), "Unknown file type: nonsense\n");
    }
}

#[test]
fn cu_file_types_exclude_other_formats_from_the_service() {
    let people = fixture("people.csv");
    let o = run(&[
        "--use-cu",
        "--cu-endpoint",
        "https://fake-cu",
        "--cu-file-types",
        " , PDF, JPEG,, WAV, ",
        people.to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
}

#[test]
fn cu_endpoint_environment_default_and_flag_override() {
    let people = fixture("people.csv");
    let o = command(&["--use-cu", people.to_str().unwrap()])
        .env("MARKITDOWN_CU_ENDPOINT", "https://from-env")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
    let o = command(&[
        "--use-cu",
        "--cu-endpoint",
        "https://flag",
        people.to_str().unwrap(),
    ])
    .env("MARKITDOWN_CU_ENDPOINT", "")
    .output()
    .unwrap();
    assert_eq!(o.status.code(), Some(0));
}

#[test]
fn conversion_errors_go_to_stderr_with_status_one() {
    let o = run(&["definitely-missing-file.csv"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");
    assert!(err(&o).starts_with("markitfast: "));
}

#[test]
fn unrecognized_input_says_how_to_name_its_type() {
    let binary = [0, 1, 2, 0xff];
    let o = run_stdin(&[], &binary);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");
    assert_eq!(
        err(&o),
        "markitfast: unsupported format: the file type was not recognized; \
         if you know it, pass -x/--extension (for example -x pdf)\n"
    );
    // A known extension is still reported as it is.
    let o = run_stdin(&["-x", "xyz"], &binary);
    assert_eq!(err(&o), "markitfast: unsupported format: .xyz\n");
}

#[test]
fn data_and_file_uris_are_sources() {
    let o = run(&[
        "-x",
        "csv",
        "data:text/csv;base64,bmFtZSxjaXR5CkFkYSxMb25kb24K",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(
        out(&o),
        "| name | city |\n| --- | --- |\n| Ada | London |\n"
    );
    let uri = format!(
        "file://{}",
        fixture("people.csv").canonicalize().unwrap().display()
    );
    let o = run(&[&uri]);
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
}

#[test]
fn uri_sources_are_parsed_like_markitdown() {
    let path = fixture("people.csv").canonicalize().unwrap();
    let mut path = path.to_str().unwrap().to_owned();
    // `\\?\C:\dir` is not a URI path; the URI form is `/C:/dir`.
    if let Some(local) = path.strip_prefix(r"\\?\") {
        path = format!("/{}", local.replace('\\', "/"));
    }
    for uri in [
        format!("FILE://{path}"),
        format!("file://{path}?version=2"),
        format!("File://{path}#row-2"),
        "DATA:text/csv;base64,bmFtZSxjaXR5CkFkYSxMb25kb24KTGludXMsSGVsc2lua2kK".to_owned(),
    ] {
        let o = run(&["-x", "csv", &uri]);
        assert_eq!(o.status.code(), Some(0), "{uri}: {}", err(&o));
        assert_eq!(out(&o), format!("{PEOPLE_MD}\n"), "{uri}");
    }
}

#[cfg(not(feature = "http"))]
#[test]
fn offline_build_rejects_network_sources_without_echoing_urls() {
    let result = run(&["https://example.invalid/signed?secret=private"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(err(&result).contains("http feature"));
    assert!(!err(&result).contains("private"));
}

#[cfg(feature = "http")]
#[test]
fn http_sources_respect_response_hints_limits_and_status() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/download?secret=private",
        listener.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        for response in [
            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream; Charset=\"windows-1252\"\r\nContent-Disposition: attachment; filename=\"table.csv\"\r\n\r\nname,price\nbook,\x80".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 9999999999\r\n\r\n",
            b"HTTP/1.1 404 Not Found\r\n\r\n",
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).unwrap() > 0);
            stream.write_all(response).unwrap();
        }
    });
    let fetch = || {
        command(&[&url])
            .env("NO_PROXY", "127.0.0.1")
            .output()
            .unwrap()
    };
    let result = fetch();
    assert!(result.status.success(), "{}", err(&result));
    assert!(out(&result).contains("| book | € |"));
    let too_large = fetch();
    assert_eq!(too_large.status.code(), Some(1));
    assert!(err(&too_large).contains("byte limit"));
    let missing = fetch();
    assert_eq!(missing.status.code(), Some(1));
    assert!(err(&missing).contains("404"));
    assert!(!err(&missing).contains("private"));
    server.join().unwrap();
}

#[cfg(feature = "python-plugins")]
#[test]
fn plugins_require_an_explicit_interpreter_path() {
    let result = command(&["--list-plugins"])
        .env("MARKITFAST_PLUGIN_PYTHON", "python")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(err(&result).contains("absolute path"));
}

fn scanned_pdf() -> String {
    fixture("pdf/sample_scanned_image.pdf")
        .to_str()
        .unwrap()
        .to_owned()
}

#[test]
fn scanned_pdf_output_is_unchanged_and_silent_by_default() {
    let o = run(&[&scanned_pdf()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), "\n");
    assert_eq!(err(&o), "");
}

#[test]
fn warn_scanned_pages_reports_on_stderr_only() {
    let o = run(&["--warn-scanned-pages", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), "\n");
    assert_eq!(
        err(&o),
        "markitfast: warning: page 1: no text layer (scanned or image-only page); \
         enable OCR to extract its text\n"
    );

    let text = fixture("pdf/sample_prose.pdf");
    let o = run(&["--warn-scanned-pages", text.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(err(&o), "");
}

#[test]
fn fail_on_scanned_pages_exits_one_without_output() {
    let path = scratch("scanned.md");
    let _ = std::fs::remove_file(&path);
    let o = run(&[
        "--fail-on-scanned-pages",
        &scanned_pdf(),
        "-o",
        path.to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");
    assert!(err(&o).contains("markitfast: warning: page 1: no text layer"));
    assert!(err(&o).ends_with("(--fail-on-scanned-pages)\n"));
    assert!(!path.exists());

    let o = run(&[
        "--fail-on-scanned-pages",
        fixture("people.csv").to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(out(&o), format!("{PEOPLE_MD}\n"));
}

#[test]
fn ocr_rejects_unknown_backends() {
    let o = run(&["--ocr=paddle", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).ends_with(
        "markitfast: error: argument --ocr: invalid choice: 'paddle' (choose from 'tesseract', 'builtin', 'llm')\n"
    ));
}

#[cfg(not(feature = "ocr"))]
#[test]
fn ocr_needs_the_ocr_feature() {
    let o = run(&["--ocr", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(out(&o), "");
    assert_eq!(
        err(&o),
        "markitfast: --ocr=tesseract requires the 'ocr' feature to be enabled\n"
    );
    // The flag is blamed, not the input, which need not be a PDF.
    let o = run(&["--ocr=llm", fixture("people.csv").to_str().unwrap()]);
    assert_eq!(
        err(&o),
        "markitfast: --ocr=llm requires the 'ocr' feature to be enabled\n"
    );
}

#[cfg(feature = "ocr")]
#[test]
fn ocr_tesseract_reads_the_scanned_fixture() {
    let available = Command::new("tesseract")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !available {
        eprintln!("note: tesseract is not on PATH; skipping the CLI OCR test");
        return;
    }
    let o = run(&["--ocr", "--ocr-language", "en", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "SCANNED PAGE NO TEXT LAYER\n");
}

#[cfg(feature = "ocr-builtin")]
#[test]
fn ocr_builtin_reads_the_scanned_fixture_without_any_program() {
    // An empty PATH proves that nothing external is started.
    let o = command(&["--ocr=builtin", &scanned_pdf()])
        .env("PATH", "")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "SCANNED PAGE NO TEXT LAYER\n");
}

#[cfg(not(feature = "ocr-builtin"))]
#[test]
fn ocr_builtin_needs_its_feature() {
    let o = run(&["--ocr=builtin", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        err(&o),
        "markitfast: --ocr=builtin requires the 'ocr-builtin' feature to be enabled\n"
    );
}

#[cfg(feature = "ocr")]
#[test]
fn ocr_rejects_unsafe_languages() {
    let o = run(&["--ocr", "--ocr-language=--psm 0", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("unsupported OCR language"), "{}", err(&o));
}

#[cfg(all(feature = "ocr", not(feature = "llm")))]
#[test]
fn ocr_llm_needs_the_llm_feature() {
    let o = run(&["--ocr=llm", &scanned_pdf()]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        err(&o),
        "markitfast: --ocr=llm requires the 'llm' feature to be enabled\n"
    );
}

#[cfg(all(feature = "ocr", feature = "llm"))]
#[test]
fn ocr_llm_needs_a_configured_model() {
    let o = command(&["--ocr", "llm", &scanned_pdf()])
        .env_remove("MARKITFAST_LLM_MODEL")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("MARKITFAST_LLM_MODEL"), "{}", err(&o));
}
