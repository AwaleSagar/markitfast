//! Format detection from explicit hints, magic bytes, container structure, and content sniffing.

use std::io::{Cursor, Read as _};
use std::path::Path;

use quick_xml::Reader as XmlReader;
use quick_xml::events::Event as XmlEvent;

use crate::StreamInfo;
use crate::converter::{normalize_extension, parse_mimetype_and_charset};

/// OLE Compound File Binary header signature.
const OLE_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Maximum number of ZIP/CFB entries inspected during format detection.
const MAX_SNIFF_ENTRIES: usize = 2048;
/// Maximum bytes read from an EPUB `mimetype` entry during detection.
const MAX_EPUB_MIMETYPE_BYTES: u64 = 64;
/// Maximum prefix bytes decoded when sniffing text, HTML, XML, JSON, or IPYNB.
const MAX_TEXT_SNIFF_BYTES: usize = 64 * 1024;
/// Maximum XML events scanned when probing for RSS/Atom/HTML root tags.
const MAX_XML_SNIFF_EVENTS: usize = 64;
/// Maximum payload size parsed with `serde_json` during content sniffing.
const MAX_JSON_PARSE_BYTES: usize = 256 * 1024;

/// Fill in format metadata (`extension`, `mimetype`, `charset`) from explicit hints,
/// magic bytes, ZIP/OLE container structures, and content sniffing.
///
/// Explicit caller hints (`extension`, `mimetype`, `charset`, `filename`, `local_path`,
/// `url`) are normalized and respected. Binary formats never receive a text `charset`,
/// ensuring [`crate::converters::PlainTextConverter`] never claims them.
pub fn detect(bytes: &[u8], info: &StreamInfo) -> StreamInfo {
    let mut out = normalize_hints(info);

    // 1. If extension is missing, try deriving it from filename, local_path, or url.
    if out.extension.is_none() {
        out.extension = extension_from_hints(&out);
    }

    // 2. If extension is still missing and mimetype was given, map MIME -> extension
    //    (with content refinement for XML feeds and Jupyter JSON).
    if out.extension.is_none()
        && let Some(mime) = out.mimetype_essence().map(str::to_string)
    {
        out.extension = extension_from_mimetype(&mime, bytes).map(str::to_string);
    }

    // 3. If extension is already known (from explicit hint, filename, or MIME), fill
    //    any missing mimetype and text BOM charset without overriding caller intent.
    if let Some(ext) = out.extension.clone() {
        if out.mimetype.is_none() {
            out.mimetype = mimetype_for_extension(&ext).map(str::to_string);
        }
        if out.charset.is_none() && is_text_extension(&ext) {
            out.charset = sniff_text_charset(bytes).map(|(label, _)| label.to_string());
        }
        return out;
    }

    // 4. Sniff binary magic bytes and container structures.
    if let Some((ext, mime)) = sniff_binary(bytes) {
        out.extension = Some(ext.to_string());
        if out.mimetype.is_none() {
            out.mimetype = Some(mime.to_string());
        }
        return out;
    }

    // 5. Sniff text encodings and text-based formats (HTML, RSS, Atom, XML, IPYNB, JSON, plain text).
    if let Some((ext, mime, charset)) = sniff_text_format(bytes, out.charset.as_deref()) {
        out.extension = Some(ext.to_string());
        if out.mimetype.is_none() {
            out.mimetype = Some(mime.to_string());
        }
        if out.charset.is_none() {
            out.charset = Some(charset.to_string());
        }
    }

    out
}

/// Produce an ordered list of [`StreamInfo`] guesses for `bytes` and `info`,
/// matching MarkItDown's `_get_stream_info_guesses` pattern.
///
/// The first entry always honors explicit caller hints (`detect(bytes, info)`).
/// When an explicit extension or MIME hint disagrees with what content sniffing
/// detects from `bytes` (for example, a `.docx` renamed to `.pdf` or `.bin`),
/// a second content-sniffed guess preserving `filename`, `local_path`, and `url`
/// is appended so dispatch can recover when no converter accepts the first guess.
pub fn detect_guesses(bytes: &[u8], info: &StreamInfo) -> Vec<StreamInfo> {
    let primary = detect(bytes, info);
    let fallback = fallback_guess(bytes, info, &primary);
    let mut guesses = vec![primary];
    guesses.extend(fallback);
    guesses
}

/// Probe file contents only if the explicit format did not select a converter.
/// For JSON and Office files this can otherwise parse the input twice.
pub(crate) fn fallback_guess(
    bytes: &[u8],
    info: &StreamInfo,
    primary: &StreamInfo,
) -> Option<StreamInfo> {
    if info.extension.is_none()
        && info.mimetype.is_none()
        && info.filename.is_none()
        && info.local_path.is_none()
        && info.url.is_none()
    {
        return None;
    }

    let mut sniffed = detect(bytes, &StreamInfo::default());
    if sniffed.extension.is_none()
        || (sniffed.extension == primary.extension && sniffed.mimetype == primary.mimetype)
    {
        return None;
    }
    sniffed.filename.clone_from(&primary.filename);
    sniffed.local_path.clone_from(&primary.local_path);
    sniffed.url.clone_from(&primary.url);
    Some(sniffed)
}

fn normalize_hints(info: &StreamInfo) -> StreamInfo {
    let mut out = info.clone();
    out.extension = info.extension.as_deref().and_then(normalize_extension);
    if let Some(raw_mime) = info.mimetype.as_deref() {
        let (essence, parsed_charset) = parse_mimetype_and_charset(raw_mime);
        out.mimetype = essence;
        if out.charset.is_none() {
            out.charset = parsed_charset;
        }
    }
    if let Some(cs) = info.charset.as_deref() {
        let trimmed = cs.trim().to_lowercase();
        out.charset = (!trimmed.is_empty()).then_some(trimmed);
    }
    out
}

fn extension_from_hints(info: &StreamInfo) -> Option<String> {
    for path_str in [info.filename.as_deref(), info.local_path.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(ext) = Path::new(path_str).extension()
            && let Some(norm) = normalize_extension(&ext.to_string_lossy())
        {
            return Some(norm);
        }
    }
    if let Some(url_str) = info.url.as_deref()
        && let Ok(parsed) = url::Url::parse(url_str)
        && let Some(seg) = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
    {
        let decoded = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
        if let Some(ext) = Path::new(decoded.as_ref()).extension()
            && let Some(norm) = normalize_extension(&ext.to_string_lossy())
        {
            return Some(norm);
        }
    }
    None
}

fn extension_from_mimetype(mime: &str, bytes: &[u8]) -> Option<&'static str> {
    match mime {
        "text/csv" | "application/csv" => Some(".csv"),
        "application/pdf" | "application/x-pdf" => Some(".pdf"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some(".docx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        | "application/vnd.openxmlformats-officedocument.presentationml" => Some(".pptx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some(".xlsx"),
        "application/vnd.ms-excel" | "application/excel" => Some(".xls"),
        "application/msword" => Some(".doc"),
        "application/vnd.ms-powerpoint" => Some(".ppt"),
        "application/epub" | "application/epub+zip" | "application/x-epub+zip" => Some(".epub"),
        "application/vnd.ms-outlook" => Some(".msg"),
        "application/zip" | "application/x-zip-compressed" => Some(sniff_zip_subtype(bytes).0),
        "text/html" | "application/xhtml+xml" | "application/xhtml" => Some(".html"),
        "application/rss+xml" | "application/rss" => Some(".rss"),
        "application/atom+xml" | "application/atom" => Some(".atom"),
        "application/xml" | "text/xml" => {
            if let Some((sample, _)) = decode_text_sample(bytes, None)
                && let Some((xml_ext, _)) = sniff_xml_root(&sample)
            {
                return Some(xml_ext);
            }
            Some(".xml")
        }
        "application/x-ipynb+json" => Some(".ipynb"),
        "application/json" | "text/json" => {
            if is_ipynb_json(bytes) {
                Some(".ipynb")
            } else {
                Some(".json")
            }
        }
        "image/jpeg" | "image/jpg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/gif" => Some(".gif"),
        "image/webp" => Some(".webp"),
        "image/tiff" => Some(".tiff"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some(".wav"),
        "audio/mpeg" | "audio/mp3" => Some(".mp3"),
        "audio/mp4" | "audio/x-m4a" => Some(".m4a"),
        "video/mp4" => Some(".mp4"),
        "audio/flac" => Some(".flac"),
        "audio/ogg" => Some(".ogg"),
        "text/markdown" | "application/markdown" => Some(".md"),
        "text/plain" => Some(".txt"),
        _ if mime.starts_with("text/") => Some(".txt"),
        _ => None,
    }
}

fn mimetype_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        ".csv" => Some("text/csv"),
        ".pdf" => Some("application/pdf"),
        ".docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        ".pptx" => {
            Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
        }
        ".xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        ".xls" => Some("application/vnd.ms-excel"),
        ".doc" => Some("application/msword"),
        ".ppt" => Some("application/vnd.ms-powerpoint"),
        ".epub" => Some("application/epub+zip"),
        ".msg" => Some("application/vnd.ms-outlook"),
        ".zip" => Some("application/zip"),
        ".html" | ".htm" | ".xhtml" => Some("text/html"),
        ".rss" => Some("application/rss+xml"),
        ".atom" => Some("application/atom+xml"),
        ".xml" => Some("application/xml"),
        ".ipynb" => Some("application/x-ipynb+json"),
        ".json" | ".jsonl" => Some("application/json"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".png" => Some("image/png"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        ".tif" | ".tiff" => Some("image/tiff"),
        ".wav" => Some("audio/x-wav"),
        ".mp3" => Some("audio/mpeg"),
        ".m4a" => Some("audio/mp4"),
        ".mp4" => Some("video/mp4"),
        ".flac" => Some("audio/flac"),
        ".ogg" => Some("audio/ogg"),
        ".md" | ".markdown" => Some("text/markdown"),
        ".txt" | ".text" => Some("text/plain"),
        _ => None,
    }
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        ".txt"
            | ".text"
            | ".md"
            | ".markdown"
            | ".csv"
            | ".json"
            | ".jsonl"
            | ".xml"
            | ".rss"
            | ".atom"
            | ".html"
            | ".htm"
            | ".xhtml"
            | ".ipynb"
    )
}

/// Limit both detection and PDF loading to the same header search window.
pub(crate) fn pdf_header_window(bytes: &[u8]) -> &[u8] {
    bytes.get(..1024).unwrap_or(bytes)
}

fn sniff_binary(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    // Only skip a UTF-8 BOM and whitespace so embedded PDFs don't claim other formats.
    let head = pdf_header_window(bytes);
    let body = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    if body.trim_ascii_start().starts_with(b"%PDF-") {
        return Some((".pdf", "application/pdf"));
    }

    // ZIP container: distinguish EPUB, DOCX, PPTX, XLSX, generic ZIP.
    if is_zip_magic(bytes) {
        return Some(sniff_zip_subtype(bytes));
    }

    // OLE / Compound File Binary: distinguish MSG, XLS, DOC, PPT, generic OLE.
    if bytes.starts_with(OLE_MAGIC) {
        return Some(sniff_ole_subtype(bytes));
    }

    // Images.
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some((".png", "image/png"));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some((".jpg", "image/jpeg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some((".gif", "image/gif"));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some((".webp", "image/webp"));
    }
    if bytes.starts_with(&[b'I', b'I', 0x2A, 0x00]) || bytes.starts_with(&[b'M', b'M', 0x00, 0x2A])
    {
        return Some((".tiff", "image/tiff"));
    }

    // Audio / Media containers.
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return Some((".wav", "audio/x-wav"));
    }
    if bytes.starts_with(b"ID3") && bytes.len() >= 10 {
        return Some((".mp3", "audio/mpeg"));
    }
    if (bytes.starts_with(&[0xFF, 0xFB])
        || bytes.starts_with(&[0xFF, 0xF3])
        || bytes.starts_with(&[0xFF, 0xF2]))
        && std::str::from_utf8(bytes).is_err()
    {
        return Some((".mp3", "audio/mpeg"));
    }
    if bytes.starts_with(b"fLaC") {
        return Some((".flac", "audio/flac"));
    }
    if bytes.starts_with(b"OggS") {
        return Some((".ogg", "audio/ogg"));
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        if bytes.get(8..12) == Some(b"M4A ") {
            return Some((".m4a", "audio/mp4"));
        }
        return Some((".mp4", "video/mp4"));
    }

    None
}

/// Returns `true` if `bytes` begins with a ZIP local header, empty archive, or spanned marker.
pub(crate) fn is_zip_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

fn sniff_zip_subtype(bytes: &[u8]) -> (&'static str, &'static str) {
    let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) else {
        return (".zip", "application/zip");
    };

    // Check EPUB mimetype entry first (bounded to 64 bytes).
    if let Ok(entry) = archive.by_name("mimetype") {
        let mut mime_buf = Vec::new();
        if entry
            .take(MAX_EPUB_MIMETYPE_BYTES)
            .read_to_end(&mut mime_buf)
            .is_ok()
        {
            let trimmed = String::from_utf8_lossy(&mime_buf);
            if trimmed.trim() == "application/epub+zip" {
                return (".epub", "application/epub+zip");
            }
        }
    }

    let mut has_epub_container = false;
    let mut has_word = false;
    let mut has_ppt = false;
    let mut has_xl = false;

    for name in archive.file_names().take(MAX_SNIFF_ENTRIES) {
        let Ok(name) = name else {
            continue;
        };
        let norm = name.replace('\\', "/").to_ascii_lowercase();
        let trimmed = norm.trim_start_matches('/');
        if trimmed == "meta-inf/container.xml" {
            has_epub_container = true;
        } else if trimmed.starts_with("word/") {
            has_word = true;
        } else if trimmed.starts_with("ppt/") {
            has_ppt = true;
        } else if trimmed.starts_with("xl/") {
            has_xl = true;
        }
    }

    if has_epub_container {
        (".epub", "application/epub+zip")
    } else if has_word {
        (
            ".docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )
    } else if has_ppt {
        (
            ".pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        )
    } else if has_xl {
        (
            ".xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        )
    } else {
        (".zip", "application/zip")
    }
}

fn sniff_ole_subtype(bytes: &[u8]) -> (&'static str, &'static str) {
    let Ok(comp) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
        return (".ole", "application/x-ole-storage");
    };

    let mut is_msg = false;
    let mut is_xls = false;
    let mut is_doc = false;
    let mut is_ppt = false;

    for entry in comp.walk().take(MAX_SNIFF_ENTRIES) {
        let name = entry.name();
        if name.starts_with("__substg1.0_")
            || name == "__properties_version1.0"
            || name.starts_with("__recip_version1.0_")
        {
            is_msg = true;
            break;
        }
        if name.eq_ignore_ascii_case("Workbook") || name.eq_ignore_ascii_case("Book") {
            is_xls = true;
        } else if name.eq_ignore_ascii_case("WordDocument") {
            is_doc = true;
        } else if name.eq_ignore_ascii_case("PowerPoint Document") {
            is_ppt = true;
        }
    }

    if is_msg {
        (".msg", "application/vnd.ms-outlook")
    } else if is_xls {
        (".xls", "application/vnd.ms-excel")
    } else if is_doc {
        (".doc", "application/msword")
    } else if is_ppt {
        (".ppt", "application/vnd.ms-powerpoint")
    } else {
        (".ole", "application/x-ole-storage")
    }
}

type Charset = (&'static str, &'static encoding_rs::Encoding);

fn sniff_text_charset(bytes: &[u8]) -> Option<Charset> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some(("utf-8", encoding_rs::UTF_8));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some(("utf-16le", encoding_rs::UTF_16LE));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some(("utf-16be", encoding_rs::UTF_16BE));
    }
    let sample = bytes.get(..MAX_TEXT_SNIFF_BYTES).unwrap_or(bytes);
    if sample.contains(&0) {
        return None;
    }
    // An ASCII prefix can hide a legacy character later in the file. Validate
    // UTF-8 without allocating, but keep format and code-page probes bounded.
    match std::str::from_utf8(bytes) {
        Ok(_) => Some(("utf-8", encoding_rs::UTF_8)),
        Err(err) => legacy_charset(bytes, err.valid_up_to()),
    }
}

/// The encoding named by a leading XML declaration, if it can describe bytes
/// that are not UTF-8.
fn declared_xml_encoding(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let rest = bytes.strip_prefix(b"<?xml")?;
    if !rest.first()?.is_ascii_whitespace() {
        return None;
    }
    let end = rest.iter().take(256).position(|&b| b == b'>')?;
    let declaration = std::str::from_utf8(rest.get(..end)?).ok()?;
    let (_, value) = declaration.split_once("encoding")?;
    let value = value.trim_start().strip_prefix('=')?.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let (label, _) = value.get(1..)?.split_once(quote)?;
    let encoding = encoding_rs::Encoding::for_label(label.as_bytes())?;
    // UTF-16 and replacement encodings report UTF-8 as their output encoding.
    (encoding != encoding_rs::UTF_8 && encoding.output_encoding() == encoding).then_some(encoding)
}

/// Use the encoding an XML declaration names, otherwise prefer strictly
/// decodable Japanese text to the Western single-byte fallback.
pub(crate) fn legacy_charset(bytes: &[u8], valid_up_to: usize) -> Option<Charset> {
    let probe = if valid_up_to >= MAX_TEXT_SNIFF_BYTES {
        bytes.get(valid_up_to..)?
    } else {
        bytes
    };
    let sample = probe.get(..MAX_TEXT_SNIFF_BYTES).unwrap_or(probe);
    if sample
        .iter()
        .any(|&b| (b < 32 && !matches!(b, b'\t' | b'\r' | b'\n')) || b == 127)
    {
        return None;
    }
    if let Some(encoding) = declared_xml_encoding(bytes) {
        return Some((encoding.name(), encoding));
    }
    if japanese_sample(sample, sample.len() < probe.len()).is_some() {
        Some(("cp932", encoding_rs::SHIFT_JIS))
    } else {
        Some(("windows-1252", encoding_rs::WINDOWS_1252))
    }
}

// Require multiple Japanese characters in a strictly decodable text prefix.
// A bounded probe can split the final double-byte character.
fn japanese_sample(bytes: &[u8], truncated: bool) -> Option<()> {
    let decode =
        |slice| encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(slice);
    let text = decode(bytes).or_else(|| {
        let (&last, prefix) = bytes.split_last()?;
        if truncated && matches!(last, 0x81..=0x9f | 0xe0..=0xfc) {
            decode(prefix)
        } else {
            None
        }
    })?;
    let mut japanese = text
        .chars()
        .filter(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'));
    japanese.nth(1)?;
    Some(())
}

fn decode_text_sample(bytes: &[u8], charset_hint: Option<&str>) -> Option<(String, &'static str)> {
    let (charset, encoding) = charset_hint
        .and_then(|hint| encoding_rs::Encoding::for_label(hint.as_bytes()))
        .map(|enc| (enc.name(), enc))
        .or_else(|| sniff_text_charset(bytes))?;
    let sample = bytes.get(..MAX_TEXT_SNIFF_BYTES).unwrap_or(bytes);
    let (text, _, _) = encoding.decode(sample);
    Some((text.into_owned(), charset))
}

fn sniff_text_format(
    bytes: &[u8],
    charset_hint: Option<&str>,
) -> Option<(&'static str, &'static str, &'static str)> {
    let (sample, charset) = decode_text_sample(bytes, charset_hint)?;
    let trimmed = sample.trim_start();
    if trimmed.is_empty() {
        return Some((".txt", "text/plain", charset));
    }

    // HTML sniffing (case-insensitive prefix or clear root tags).
    if looks_like_html(trimmed) {
        return Some((".html", "text/html", charset));
    }

    // XML / RSS / Atom sniffing.
    if trimmed.starts_with('<')
        && let Some((ext, mime)) = sniff_xml_root(trimmed)
    {
        return Some((ext, mime, charset));
    }

    // JSON / Jupyter Notebook sniffing.
    if is_ipynb_sample(bytes, &sample) {
        return Some((".ipynb", "application/x-ipynb+json", charset));
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('[')) && looks_like_json(bytes, trimmed) {
        return Some((".json", "application/json", charset));
    }

    // Be conservative with unhinted CSV. Avoid interpreting prose with a
    // comma or a single line of text as a table.
    let mut rows = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(16);
    let header = rows.next()?;
    let commas = header.matches(',').count();
    if commas >= 2 && !header.contains('"') {
        let mut count = 0;
        for row in rows {
            if row.matches(',').count() != commas || row.contains('"') {
                return Some((".txt", "text/plain", charset));
            }
            count += 1;
        }
        if count >= 2 {
            return Some((".csv", "text/csv", charset));
        }
    }
    Some((".txt", "text/plain", charset))
}

fn looks_like_html(trimmed: &str) -> bool {
    let head_len = trimmed.len().min(512);
    let mut boundary = head_len;
    while boundary > 0 && !trimmed.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let head = trimmed.get(..boundary).unwrap_or("").to_ascii_lowercase();
    head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<head")
        || head.starts_with("<body")
}

fn sniff_xml_root(trimmed: &str) -> Option<(&'static str, &'static str)> {
    let has_xml_decl = trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("<?xml"));
    let mut reader = XmlReader::from_str(trimmed);
    reader.config_mut().trim_text(true);

    let mut root_tag: Option<String> = None;
    let mut is_atom_ns = false;
    let mut has_entry = false;

    for _ in 0..MAX_XML_SNIFF_EVENTS {
        match reader.read_event() {
            Ok(XmlEvent::Start(ref e)) | Ok(XmlEvent::Empty(ref e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_ascii_lowercase();
                if root_tag.is_none() {
                    if name == "feed" {
                        for attr in e.attributes().flatten() {
                            if attr.value.as_ref() == b"http://www.w3.org/2005/Atom" {
                                is_atom_ns = true;
                            }
                        }
                    }
                    root_tag = Some(name.clone());
                    match name.as_str() {
                        "rss" | "rdf" => return Some((".rss", "application/rss+xml")),
                        "html" => return Some((".html", "text/html")),
                        "feed" if is_atom_ns => return Some((".atom", "application/atom+xml")),
                        "feed" => {}
                        _ => {
                            return has_xml_decl.then_some((".xml", "application/xml"));
                        }
                    }
                } else if root_tag.as_deref() == Some("feed") && name == "entry" {
                    has_entry = true;
                    break;
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }

    if root_tag.as_deref() == Some("feed") && (is_atom_ns || has_entry) {
        return Some((".atom", "application/atom+xml"));
    }
    has_xml_decl.then_some((".xml", "application/xml"))
}

fn is_ipynb_json(bytes: &[u8]) -> bool {
    if let Some((sample, _)) = decode_text_sample(bytes, None) {
        return is_ipynb_sample(bytes, &sample);
    }
    false
}

fn is_ipynb_sample(bytes: &[u8], sample: &str) -> bool {
    let trimmed = sample.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    if bytes.len() <= MAX_JSON_PARSE_BYTES {
        let mut body = bytes;
        while let Some(rest) = body.strip_prefix(b"\xef\xbb\xbf") {
            body = rest;
        }
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_slice::<serde_json::Value>(body)
        {
            return map.contains_key("nbformat") && map.contains_key("nbformat_minor");
        }
        return false;
    }
    trimmed.contains("\"nbformat\"") && trimmed.contains("\"nbformat_minor\"")
}

fn looks_like_json(bytes: &[u8], trimmed: &str) -> bool {
    if bytes.len() <= MAX_JSON_PARSE_BYTES {
        let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        return serde_json::from_slice::<serde_json::Value>(body).is_ok();
    }
    // For very large payloads, check matching outer delimiter.
    let end = bytes.iter().rev().find(|b| !b.is_ascii_whitespace());
    (trimmed.starts_with('{') && end == Some(&b'}'))
        || (trimmed.starts_with('[') && end == Some(&b']'))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (name, content) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(content).unwrap();
            }
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn build_ole(streams: &[&str]) -> Vec<u8> {
        let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        for name in streams {
            let mut s = comp.create_stream(name).unwrap();
            s.write_all(b"test").unwrap();
        }
        comp.into_inner().into_inner()
    }

    #[test]
    fn keeps_given_extension() {
        let info = StreamInfo::with_extension("csv");
        assert_eq!(
            detect(b"%PDF-1.7", &info).extension.as_deref(),
            Some(".csv")
        );
    }

    #[test]
    fn detects_pdf_images_audio_and_text() {
        let none = StreamInfo::default();
        assert_eq!(
            detect(b"%PDF-1.7", &none).extension.as_deref(),
            Some(".pdf")
        );
        assert_eq!(
            detect(b"\x89PNG\r\n\x1a\n", &none).extension.as_deref(),
            Some(".png")
        );
        assert_eq!(
            detect(b"\xFF\xD8\xFF\xE0", &none).extension.as_deref(),
            Some(".jpg")
        );
        assert_eq!(
            detect(b"RIFF\x24\x00\x00\x00WAVE", &none)
                .extension
                .as_deref(),
            Some(".wav")
        );
        assert_eq!(detect(b"hello", &none).extension.as_deref(), Some(".txt"));
        assert_eq!(detect(b"\x00\x01\x02\x80\xFF", &none).extension, None);
    }

    #[test]
    fn pdf_sniffing_requires_a_leading_signature_within_the_first_kibibyte() {
        let none = StreamInfo::default();
        let mut padded = vec![b' '; 1024 - b"%PDF-".len()];
        padded.extend_from_slice(b"%PDF-1.7");
        assert_eq!(detect(&padded, &none).extension.as_deref(), Some(".pdf"));
        padded.insert(0, b' ');
        assert_eq!(detect(&padded, &none).extension.as_deref(), Some(".txt"));

        let text = b"A PDF starts with %PDF-1.7";
        assert_eq!(detect(text, &none).extension.as_deref(), Some(".txt"));
        let zip = build_zip(&[("embedded.pdf", b"%PDF-1.7")]);
        assert_eq!(detect(&zip, &none).extension.as_deref(), Some(".zip"));
    }

    #[test]
    fn detects_zip_office_and_epub_subtypes() {
        let none = StreamInfo::default();
        let docx = build_zip(&[("word/document.xml", b"<w:document/>")]);
        assert_eq!(detect(&docx, &none).extension.as_deref(), Some(".docx"));

        let pptx = build_zip(&[("ppt/presentation.xml", b"<p:presentation/>")]);
        assert_eq!(detect(&pptx, &none).extension.as_deref(), Some(".pptx"));

        let xlsx = build_zip(&[("xl/workbook.xml", b"<workbook/>")]);
        assert_eq!(detect(&xlsx, &none).extension.as_deref(), Some(".xlsx"));

        let epub = build_zip(&[("mimetype", b"application/epub+zip")]);
        assert_eq!(detect(&epub, &none).extension.as_deref(), Some(".epub"));

        let generic = build_zip(&[("notes.txt", b"hi")]);
        assert_eq!(detect(&generic, &none).extension.as_deref(), Some(".zip"));
    }

    #[test]
    fn detects_ole_msg_and_xls_subtypes() {
        let none = StreamInfo::default();
        let msg = build_ole(&["__properties_version1.0", "__substg1.0_0037001F"]);
        assert_eq!(detect(&msg, &none).extension.as_deref(), Some(".msg"));

        let xls = build_ole(&["Workbook"]);
        assert_eq!(detect(&xls, &none).extension.as_deref(), Some(".xls"));
    }

    #[test]
    fn detects_html_rss_atom_xml_ipynb_json_and_utf16() {
        let none = StreamInfo::default();
        assert_eq!(
            detect(b"<!DOCTYPE html><html><body>Hi</body></html>", &none)
                .extension
                .as_deref(),
            Some(".html")
        );
        assert_eq!(
            detect(
                b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel/></rss>",
                &none
            )
            .extension
            .as_deref(),
            Some(".rss")
        );
        assert_eq!(
            detect(
                b"<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\"><entry/></feed>",
                &none
            )
            .extension
            .as_deref(),
            Some(".atom")
        );
        assert_eq!(
            detect(b"<?xml version=\"1.0\"?><note><body/></note>", &none)
                .extension
                .as_deref(),
            Some(".xml")
        );
        assert_eq!(
            detect(
                b"{\"nbformat\": 4, \"nbformat_minor\": 5, \"cells\": []}",
                &none
            )
            .extension
            .as_deref(),
            Some(".ipynb")
        );
        assert_eq!(
            detect(b"{\"hello\": \"world\"}", &none)
                .extension
                .as_deref(),
            Some(".json")
        );

        let utf16 = b"\xFF\xFEh\x00i\x00";
        let utf16_info = detect(utf16, &none);
        assert_eq!(utf16_info.extension.as_deref(), Some(".txt"));
        assert_eq!(utf16_info.charset.as_deref(), Some("utf-16le"));
    }

    #[test]
    fn dispatch_preserves_content_fallback_for_unknown_extensions() {
        let bytes = b"<html><body><h1>Title</h1></body></html>";
        let info = StreamInfo::from_path(Path::new("page.unknown"));
        let guesses = detect_guesses(bytes, &info);
        assert_eq!(guesses.len(), 2);
        assert_eq!(guesses[0].extension.as_deref(), Some(".unknown"));
        assert_eq!(guesses[1].extension.as_deref(), Some(".html"));
        assert_eq!(guesses[1].local_path, info.local_path);
        let result = crate::MarkItFast::new()
            .convert_bytes(bytes, &info)
            .unwrap();
        assert_eq!(result.markdown, "# Title");
        assert_eq!(detect_guesses(bytes, &guesses[1]).len(), 1);
    }

    #[test]
    fn respects_mimetype_and_url_hints() {
        let mime_info = StreamInfo::with_mimetype("text/csv; charset=utf-8");
        let detected = detect(b"a,b\n1,2\n", &mime_info);
        assert_eq!(detected.extension.as_deref(), Some(".csv"));
        assert_eq!(detected.charset.as_deref(), Some("utf-8"));

        let url_info = StreamInfo::with_url("https://en.wikipedia.org/wiki/Rust");
        let html_detected = detect(b"<!DOCTYPE html><html><body>Rust</body></html>", &url_info);
        assert_eq!(html_detected.extension.as_deref(), Some(".html"));
        assert_eq!(
            html_detected.url.as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust")
        );
    }
}
