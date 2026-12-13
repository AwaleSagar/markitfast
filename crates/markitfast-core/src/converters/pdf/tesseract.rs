//! OCR backend that runs the Tesseract command-line program.
//!
//! The page image is written to Tesseract's standard input and the text is read
//! from its standard output, so no temporary files are created. The program is
//! started directly with [`Command`] and explicit arguments (never through a
//! shell), its output is bounded, and it is killed when the conversion
//! deadline or the backend's own timeout passes.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::ocr::{PdfOcrBackend, ScannedPageImage};
use crate::{Error, ResourceTracker, Result};

/// Default per-image time limit, applied even when the conversion has no timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest recognized text read from Tesseract for one image (16 MiB).
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// Largest diagnostic output read from Tesseract's standard error.
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Characters of standard error quoted in an error message.
const MAX_STDERR_IN_ERROR: usize = 400;
/// Longest pause between checks on whether Tesseract has exited.
const MAX_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Two-letter ISO 639-1 codes and the Tesseract language data they map to.
const LANGUAGE_CODES: &[(&str, &str)] = &[
    ("af", "afr"),
    ("ar", "ara"),
    ("bg", "bul"),
    ("bn", "ben"),
    ("ca", "cat"),
    ("cs", "ces"),
    ("cy", "cym"),
    ("da", "dan"),
    ("de", "deu"),
    ("el", "ell"),
    ("en", "eng"),
    ("es", "spa"),
    ("et", "est"),
    ("eu", "eus"),
    ("fa", "fas"),
    ("fi", "fin"),
    ("fr", "fra"),
    ("ga", "gle"),
    ("gl", "glg"),
    ("he", "heb"),
    ("hi", "hin"),
    ("hr", "hrv"),
    ("hu", "hun"),
    ("id", "ind"),
    ("is", "isl"),
    ("it", "ita"),
    ("ja", "jpn"),
    ("ko", "kor"),
    ("lt", "lit"),
    ("lv", "lav"),
    ("ms", "msa"),
    ("mt", "mlt"),
    ("nb", "nor"),
    ("nl", "nld"),
    ("nn", "nor"),
    ("no", "nor"),
    ("pl", "pol"),
    ("pt", "por"),
    ("ro", "ron"),
    ("ru", "rus"),
    ("sk", "slk"),
    ("sl", "slv"),
    ("sq", "sqi"),
    ("sr", "srp"),
    ("sv", "swe"),
    ("sw", "swa"),
    ("ta", "tam"),
    ("th", "tha"),
    ("tr", "tur"),
    ("uk", "ukr"),
    ("ur", "urd"),
    ("vi", "vie"),
];

/// [`PdfOcrBackend`] that runs the `tesseract` program on each scanned page image.
///
/// Requires Tesseract 4 or later. [`crate::ConversionOptions::language`] selects the
/// language data: Tesseract codes (`"eng"`, `"deu+eng"`, `"chi_sim"`) are passed
/// through, and BCP-47 tags (`"en"`, `"de-CH"`, `"zh-Hant"`) are mapped to them.
/// Without a language, Tesseract uses English.
///
/// ```no_run
/// use std::sync::Arc;
/// use markitfast_core::converters::PdfConverter;
/// use markitfast_core::converters::pdf::TesseractOcr;
///
/// let pdf = PdfConverter::with_ocr_backend(Arc::new(TesseractOcr::new()));
/// ```
#[derive(Debug, Clone)]
pub struct TesseractOcr {
    executable: PathBuf,
    timeout: Duration,
}

impl Default for TesseractOcr {
    fn default() -> Self {
        Self::new()
    }
}

impl TesseractOcr {
    /// Run `tesseract` from `PATH` with a 120-second limit per image.
    pub fn new() -> Self {
        Self {
            executable: PathBuf::from("tesseract"),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Run the Tesseract program at `path` instead of looking it up on `PATH`.
    #[must_use]
    pub fn with_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = path.into();
        self
    }

    /// Return `self` with a per-image time limit. The conversion's own
    /// [`crate::ConversionOptions::timeout`] still applies when it is shorter.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The program that is run.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// Whether the program can be started (`tesseract --version` succeeds).
    pub fn is_available(&self) -> bool {
        Command::new(&self.executable)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn run(
        &self,
        image: &ScannedPageImage,
        language: Option<&str>,
        tracker: Option<&ResourceTracker>,
    ) -> Result<String> {
        if let Some(tracker) = tracker {
            tracker.check_timeout()?;
        }
        let Some(file) = image.encode(true)? else {
            return Ok(String::new());
        };
        let language = language
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(tesseract_language)
            .transpose()?;

        // Stop at whichever comes first: this backend's limit or the conversion deadline.
        let own_deadline = Instant::now().checked_add(self.timeout);
        let mut deadline = own_deadline.map(|at| (at, self.timeout));
        if let Some(tracker) = tracker
            && let (Some(at), Some(limit)) = (tracker.deadline(), tracker.timeout())
            && deadline.is_none_or(|(own, _)| at < own)
        {
            deadline = Some((at, limit));
        }

        let mut command = Command::new(&self.executable);
        command.arg("stdin").arg("stdout");
        if let Some(language) = &language {
            command.arg("-l").arg(language);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().map_err(|e| self.spawn_error(&e))?;
        let mut guard = ChildGuard(Some(child));
        let child = guard.child()?;

        let stdin = child.stdin.take();
        let input = file.bytes;
        let writer = thread::spawn(move || -> std::io::Result<()> {
            if let Some(mut stdin) = stdin {
                // A program that exits early closes the pipe; its status reports why.
                match stdin.write_all(&input) {
                    Err(e) if e.kind() != ErrorKind::BrokenPipe => return Err(e),
                    _ => {}
                }
            }
            Ok(())
        });
        let stdout = spawn_reader(child.stdout.take(), MAX_OUTPUT_BYTES);
        let stderr = spawn_reader(child.stderr.take(), MAX_STDERR_BYTES);

        let status = wait_with_deadline(child, deadline);
        let status = match status {
            Ok(status) => status,
            Err(err) => {
                // Kill before joining so the I/O threads see closed pipes.
                drop(guard);
                let _ = join(writer);
                let _ = join(stdout);
                let _ = join(stderr);
                return Err(err);
            }
        };
        guard.0 = None;

        join(writer)??;
        let output = join(stdout)??;
        let diagnostics = join(stderr)??;

        if !status.success() {
            let message = String::from_utf8_lossy(&diagnostics);
            let message: String = message.trim().chars().take(MAX_STDERR_IN_ERROR).collect();
            return Err(Error::Conversion(format!(
                "tesseract failed ({status}): {message}"
            )));
        }
        if output.len() > MAX_OUTPUT_BYTES {
            return Err(Error::PdfLimitExceeded(format!(
                "ocr output exceeds {MAX_OUTPUT_BYTES}-byte limit"
            )));
        }
        Ok(clean_output(&String::from_utf8_lossy(&output)))
    }

    fn spawn_error(&self, error: &std::io::Error) -> Error {
        if error.kind() == ErrorKind::NotFound {
            Error::MissingDependency(format!(
                "tesseract OCR program `{}` was not found; install Tesseract \
                 (https://tesseract-ocr.github.io) and put it on PATH",
                self.executable.display()
            ))
        } else {
            Error::Conversion(format!(
                "could not start tesseract `{}`: {error}",
                self.executable.display()
            ))
        }
    }
}

impl PdfOcrBackend for TesseractOcr {
    fn recognize(&self, image: &ScannedPageImage, language: Option<&str>) -> Result<String> {
        self.run(image, language, None)
    }

    fn recognize_bounded(
        &self,
        image: &ScannedPageImage,
        language: Option<&str>,
        tracker: &ResourceTracker,
    ) -> Result<String> {
        self.run(image, language, Some(tracker))
    }
}

/// Kills and reaps the child process unless it exited normally.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn child(&mut self) -> Result<&mut Child> {
        self.0
            .as_mut()
            .ok_or_else(|| Error::Conversion("tesseract process is gone".into()))
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Wait for `child`, returning [`Error::Timeout`] once `deadline` passes.
fn wait_with_deadline(
    child: &mut Child,
    deadline: Option<(Instant, Duration)>,
) -> Result<std::process::ExitStatus> {
    let Some((at, limit)) = deadline else {
        return Ok(child.wait()?);
    };
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let now = Instant::now();
        if now >= at {
            return Err(Error::Timeout { limit });
        }
        thread::sleep(pause.min(at.saturating_duration_since(now)));
        pause = (pause * 2).min(MAX_POLL_INTERVAL);
    }
}

/// Read up to `limit + 1` bytes from `pipe` on a separate thread, so a full
/// pipe never blocks the child while the caller waits for it to exit.
fn spawn_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: usize,
) -> JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(pipe) = pipe {
            let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
            pipe.take(cap).read_to_end(&mut out)?;
        }
        Ok(out)
    })
}

fn join<T>(handle: JoinHandle<std::io::Result<T>>) -> Result<std::io::Result<T>> {
    handle
        .join()
        .map_err(|_| Error::Conversion("tesseract i/o thread panicked".into()))
}

/// Map a language hint to Tesseract `-l` codes.
///
/// Accepts Tesseract codes (`"eng"`, `"chi_sim"`) and BCP-47 tags (`"en"`,
/// `"pt-BR"`, `"zh-Hans"`), joined with `+` for several languages.
///
/// # Errors
///
/// Returns [`Error::Conversion`] for a value that is neither, so arbitrary text
/// never reaches the command line.
pub(crate) fn tesseract_language(language: &str) -> Result<String> {
    let invalid = || {
        Error::Conversion(format!(
            "unsupported OCR language '{language}'; use a Tesseract code such as 'eng' or \
             'deu+eng', or a BCP-47 tag such as 'en'"
        ))
    };
    let mut codes = Vec::new();
    for part in language.split('+') {
        let part = part.trim();
        let mut subtags = part.split(['-', '_']);
        let primary = subtags.next().unwrap_or("");
        let valid = part.len() <= 32
            && (2..=3).contains(&primary.len())
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && primary.bytes().all(|b| b.is_ascii_alphabetic());
        if !valid {
            return Err(invalid());
        }
        let primary = primary.to_ascii_lowercase();
        let code = if part.contains('_') || primary.len() == 3 {
            // Already a Tesseract code (e.g. `chi_sim`, `deu`).
            part.to_ascii_lowercase()
        } else if primary == "zh" {
            let traditional = subtags
                .any(|s| matches!(s.to_ascii_lowercase().as_str(), "hant" | "tw" | "hk" | "mo"));
            if traditional { "chi_tra" } else { "chi_sim" }.to_string()
        } else {
            LANGUAGE_CODES
                .iter()
                .find(|(bcp, _)| *bcp == primary)
                .map(|(_, code)| (*code).to_string())
                .ok_or_else(invalid)?
        };
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    Ok(codes.join("+"))
}

/// Drop the trailing form feed Tesseract writes, trailing spaces, and runs of blank lines.
fn clean_output(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0usize;
    for line in text.lines() {
        let line = line.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{c}');
        let line = line.trim_start_matches('\u{c}');
        if line.trim().is_empty() {
            blank_run += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank_run > 0 { "\n\n" } else { "\n" });
        }
        blank_run = 0;
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_map_from_bcp47_and_pass_tesseract_codes_through() {
        assert_eq!(tesseract_language("en").unwrap(), "eng");
        assert_eq!(tesseract_language("en-US").unwrap(), "eng");
        assert_eq!(tesseract_language("DE").unwrap(), "deu");
        assert_eq!(tesseract_language("eng").unwrap(), "eng");
        assert_eq!(tesseract_language("deu+en").unwrap(), "deu+eng");
        assert_eq!(tesseract_language("en+eng").unwrap(), "eng");
        assert_eq!(tesseract_language("chi_sim").unwrap(), "chi_sim");
        assert_eq!(tesseract_language("zh-Hant-TW").unwrap(), "chi_tra");
        assert_eq!(tesseract_language("zh").unwrap(), "chi_sim");
    }

    #[test]
    fn unsafe_or_unknown_languages_are_rejected() {
        for bad in [
            "", "-l", "--psm 0", "en;rm", "x", "zz", "../eng", "eng+", "e n",
        ] {
            assert!(
                matches!(tesseract_language(bad), Err(Error::Conversion(_))),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn output_cleanup_drops_form_feeds_and_blank_runs() {
        assert_eq!(
            clean_output("Title  \n\n\n\nBody line\nnext\n\u{c}"),
            "Title\n\nBody line\nnext"
        );
        assert_eq!(clean_output("\u{c}"), "");
    }

    #[test]
    fn missing_program_is_a_missing_dependency_error() {
        let ocr = TesseractOcr::new().with_executable("/nonexistent/markitfast-tesseract");
        assert!(!ocr.is_available());
        let image = ScannedPageImage {
            page_number: 1,
            width: 16,
            height: 16,
            bits_per_component: 8,
            filter: None,
            bytes: vec![255; 256],
            color_components: 1,
            inverted: false,
            ccitt_k: 0,
        };
        let err = ocr.recognize(&image, None).unwrap_err();
        assert!(matches!(err, Error::MissingDependency(_)), "{err:?}");
        assert!(err.to_string().contains("tesseract"));
    }

    #[cfg(unix)]
    #[test]
    fn slow_program_is_killed_at_the_deadline() {
        // `sleep stdin stdout` fails fast on bad arguments, so use a script that waits.
        let dir = std::env::temp_dir().join(format!("markitfast-ocr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow-tesseract");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let ocr = TesseractOcr::new()
            .with_executable(&script)
            .with_timeout(Duration::from_millis(200));
        let image = ScannedPageImage {
            page_number: 1,
            width: 16,
            height: 16,
            bits_per_component: 8,
            filter: None,
            bytes: vec![255; 256],
            color_components: 1,
            inverted: false,
            ccitt_k: 0,
        };
        let started = Instant::now();
        let err = ocr.recognize(&image, None).unwrap_err();
        assert!(matches!(err, Error::Timeout { .. }), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
