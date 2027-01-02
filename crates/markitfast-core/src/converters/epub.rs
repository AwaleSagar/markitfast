//! EPUB (`.epub`) e-book converter.
//!
//! Opens EPUB containers via [`crate::archive::open_zip_archive`], parses
//! `META-INF/container.xml` and the OPF package document with `quick-xml`,
//! formats Dublin Core metadata matching Microsoft MarkItDown `v0.1.10`, and
//! delegates each `<spine>` chapter to the registered HTML converter through
//! [`ConversionContext::convert_nested`].

use std::collections::{HashMap, HashSet};
use std::path::Path;

use quick_xml::Reader as XmlReader;
use quick_xml::events::{BytesStart, Event as XmlEvent};

use crate::archive::{BoundedZipArchive, open_zip_archive, sanitize_archive_path};
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    ResourceTracker, Result, StreamInfo,
};

/// Check timeout every N XML events while streaming container/OPF documents.
const TIMEOUT_POLL_INTERVAL: usize = 1024;

/// Dublin Core metadata fields extracted from an EPUB OPF package document.
#[derive(Debug, Default)]
struct EpubMetadata {
    title: Option<String>,
    authors: Vec<String>,
    language: Option<String>,
    publisher: Option<String>,
    date: Option<String>,
    description: Option<String>,
    identifier: Option<String>,
}

/// Parsed OPF package metadata, manifest map, and spine reading order.
#[derive(Debug, Default)]
struct OpfPackage {
    metadata: EpubMetadata,
    manifest: HashMap<String, String>,
    spine: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DcField {
    Title,
    Creator,
    Language,
    Publisher,
    Date,
    Description,
    Identifier,
}

/// Converts EPUB (`.epub`) files to Markdown, matching Microsoft MarkItDown's
/// `EpubConverter`.
pub struct EpubConverter;

impl Converter for EpubConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".epub")
            || info.mimetype_essence().is_some_and(|m| {
                m == "application/epub"
                    || m == "application/epub+zip"
                    || m == "application/x-epub+zip"
                    || m.starts_with("application/epub")
            })
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let md = MarkItFast::with_options(options.clone());
        let tracker = ResourceTracker::from_options(options);
        let ctx = ConversionContext::new(options, &tracker, Some(&md));
        self.convert_with_context(bytes, info, &ctx)
    }

    fn convert_with_context(
        &self,
        bytes: &[u8],
        _info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        let (mut archive, child_ctx) = open_zip_archive(bytes, ctx)?;

        let container_bytes = archive
            .read_entry_by_name_case_insensitive("META-INF/container.xml", &child_ctx)?
            .ok_or_else(|| {
                Error::Conversion("epub archive missing META-INF/container.xml".into())
            })?;

        let raw_opf_path = parse_container_opf_path(&container_bytes, &child_ctx)?;
        let opf_path = sanitize_archive_path(&raw_opf_path)
            .ok_or_else(|| Error::Conversion(format!("invalid epub OPF path '{raw_opf_path}'")))?;

        let opf_bytes = match archive.read_entry_by_name_case_insensitive(&opf_path, &child_ctx)? {
            Some(data) => data,
            None => {
                let decoded_opf = percent_encoding::percent_decode_str(&raw_opf_path)
                    .decode_utf8_lossy()
                    .into_owned();
                let Some(decoded_clean) = sanitize_archive_path(&decoded_opf) else {
                    return Err(Error::Conversion(format!(
                        "epub archive missing package document '{opf_path}'"
                    )));
                };
                archive
                    .read_entry_by_name_case_insensitive(&decoded_clean, &child_ctx)?
                    .ok_or_else(|| {
                        Error::Conversion(format!(
                            "epub archive missing package document '{opf_path}'"
                        ))
                    })?
            }
        };

        let opf = parse_opf_package(&opf_bytes, &child_ctx)?;
        let base_dir = opf_path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        let zip_names: HashSet<String> = archive.entry_names().into_iter().collect();

        let mut sections: Vec<String> = Vec::new();
        let meta_block = format_metadata(&opf.metadata);
        if !meta_block.is_empty() {
            sections.push(meta_block);
        }

        // A spine may repeat an `idref`, and an `href` may be megabytes long, so
        // resolve each one only once.
        let mut resolutions: HashMap<&str, Option<ResolvedEntry>> = HashMap::new();
        for idref in &opf.spine {
            child_ctx.check_timeout()?;
            let resolution = resolutions.entry(idref).or_insert_with(|| {
                let href = opf.manifest.get(idref)?;
                resolve_manifest_href(base_dir, href, &zip_names, &archive)
            });
            let Some(resolved) = resolution else {
                continue;
            };

            let chapter_bytes = match *resolved {
                ResolvedEntry::Exact(ref name) => {
                    let Some(data) = archive.read_entry_by_name(name, &child_ctx)? else {
                        continue;
                    };
                    (name.clone(), data)
                }
                ResolvedEntry::Index(idx) => {
                    let entry = archive.read_entry_by_index(idx, &child_ctx)?;
                    if entry.is_dir {
                        continue;
                    }
                    (entry.name, entry.bytes)
                }
            };

            if chapter_bytes.1.is_empty() {
                continue;
            }

            let filename = Path::new(&chapter_bytes.0)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned());
            let html_info = StreamInfo {
                extension: Some(".html".into()),
                mimetype: Some("text/html".into()),
                filename,
                ..Default::default()
            };

            match child_ctx.convert_nested(&chapter_bytes.1, &html_info) {
                Ok(converted) => {
                    let trimmed = converted.markdown.trim();
                    if !trimmed.is_empty() {
                        sections.push(trimmed.to_string());
                    }
                }
                Err(err) if err.is_terminal() => return Err(err),
                Err(Error::UnsupportedFormat(_)) => continue,
                Err(err) => return Err(err),
            }
        }

        Ok(DocumentConverterResult::with_title(
            sections.join("\n\n"),
            opf.metadata.title,
        ))
    }
}

enum ResolvedEntry {
    Exact(String),
    Index(usize),
}

fn parse_container_opf_path(xml_bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<String> {
    let xml = super::decode_text(xml_bytes, None)?;
    let mut reader = XmlReader::from_reader(xml.as_bytes());
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut events = 0usize;

    loop {
        events += 1;
        if events.is_multiple_of(TIMEOUT_POLL_INTERVAL) {
            ctx.check_timeout()?;
        }
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) | Ok(XmlEvent::Empty(ref e)) => {
                if local_name_eq_ignore_ascii_case(e, b"rootfile")
                    && let Some(full_path) =
                        get_attr_ignore_case(e, b"full-path", reader.decoder())?
                {
                    let trimmed = full_path.trim();
                    if !trimmed.is_empty() {
                        return Ok(trimmed.to_string());
                    }
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!(
                    "invalid epub container.xml: {e}"
                )));
            }
            Ok(_) => {}
        }
    }

    Err(Error::Conversion(
        "epub container.xml missing rootfile full-path".into(),
    ))
}

fn parse_opf_package(xml_bytes: &[u8], ctx: &ConversionContext<'_>) -> Result<OpfPackage> {
    // EPUB allows UTF-16 here, which the reader cannot parse as bytes.
    let xml = super::decode_text(xml_bytes, None)?;
    let mut reader = XmlReader::from_reader(xml.as_bytes());
    // Preserve whitespace inside mixed-content metadata nodes such as
    // `<dc:title><span>Structured</span> Title</dc:title>`.
    reader.config_mut().trim_text(false);

    let mut pkg = OpfPackage::default();
    let mut buf = Vec::new();
    let mut events = 0usize;
    let mut metadata_depth = 0usize;
    // The reader reaches `Eof` without an error when elements are still open.
    let mut open_elements = 0usize;
    let mut active_dc: Option<(DcField, usize, String)> = None;

    loop {
        events += 1;
        if events.is_multiple_of(TIMEOUT_POLL_INTERVAL) {
            ctx.check_timeout()?;
        }
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) => {
                open_elements += 1;
                if let Some((_, ref mut nested_depth, _)) = active_dc {
                    *nested_depth += 1;
                    continue;
                }

                if local_name_eq_ignore_ascii_case(e, b"metadata") {
                    metadata_depth += 1;
                } else if let Some(field) = match_dc_field(e, metadata_depth > 0) {
                    active_dc = Some((field, 0, String::new()));
                } else if local_name_eq_ignore_ascii_case(e, b"item") {
                    record_manifest_item(e, &mut pkg.manifest, reader.decoder())?;
                } else if local_name_eq_ignore_ascii_case(e, b"itemref") {
                    record_spine_itemref(e, &mut pkg.spine, reader.decoder())?;
                }
            }
            Ok(XmlEvent::Empty(ref e)) => {
                if active_dc.is_some() {
                    continue;
                }
                if local_name_eq_ignore_ascii_case(e, b"item") {
                    record_manifest_item(e, &mut pkg.manifest, reader.decoder())?;
                } else if local_name_eq_ignore_ascii_case(e, b"itemref") {
                    record_spine_itemref(e, &mut pkg.spine, reader.decoder())?;
                }
            }
            Ok(ref event @ (XmlEvent::Text(_) | XmlEvent::GeneralRef(_))) => {
                if let Some((_, _, ref mut text_buf)) = active_dc {
                    text_buf.push_str(&super::xml_text(event));
                }
            }
            Ok(XmlEvent::CData(ref c)) => {
                if let Some((_, _, ref mut text_buf)) = active_dc {
                    text_buf.push_str(&String::from_utf8_lossy(c.as_ref()));
                }
            }
            Ok(XmlEvent::End(ref e)) => {
                open_elements = open_elements.saturating_sub(1);
                if let Some((field, nested_depth, text_buf)) = active_dc.take() {
                    if nested_depth == 0 {
                        store_dc_value(&mut pkg.metadata, field, &text_buf);
                    } else {
                        active_dc = Some((field, nested_depth - 1, text_buf));
                    }
                    continue;
                }
                if e.local_name().as_ref().eq_ignore_ascii_case(b"metadata") {
                    metadata_depth = metadata_depth.saturating_sub(1);
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(e) => {
                return Err(Error::Conversion(format!("invalid epub OPF document: {e}")));
            }
            Ok(_) => {}
        }
    }

    if open_elements != 0 {
        return Err(Error::Conversion(
            "invalid epub OPF document: unclosed element".into(),
        ));
    }

    Ok(pkg)
}

fn match_dc_field(e: &BytesStart<'_>, inside_metadata: bool) -> Option<DcField> {
    let qname = e.name();
    let raw = qname.as_ref();
    let has_dc_prefix = raw
        .split(|&b| b == b':')
        .next()
        .is_some_and(|prefix| raw.contains(&b':') && prefix.eq_ignore_ascii_case(b"dc"));

    if !has_dc_prefix && !inside_metadata {
        return None;
    }

    let local = e.local_name();
    let name = local.as_ref();
    if name.eq_ignore_ascii_case(b"title") {
        Some(DcField::Title)
    } else if name.eq_ignore_ascii_case(b"creator") {
        Some(DcField::Creator)
    } else if name.eq_ignore_ascii_case(b"language") {
        Some(DcField::Language)
    } else if name.eq_ignore_ascii_case(b"publisher") {
        Some(DcField::Publisher)
    } else if name.eq_ignore_ascii_case(b"date") {
        Some(DcField::Date)
    } else if name.eq_ignore_ascii_case(b"description") {
        Some(DcField::Description)
    } else if name.eq_ignore_ascii_case(b"identifier") {
        Some(DcField::Identifier)
    } else {
        None
    }
}

fn store_dc_value(meta: &mut EpubMetadata, field: DcField, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    match field {
        DcField::Title => {
            if meta.title.is_none() {
                meta.title = Some(trimmed.to_string());
            }
        }
        DcField::Creator => meta.authors.push(trimmed.to_string()),
        DcField::Language => {
            if meta.language.is_none() {
                meta.language = Some(trimmed.to_string());
            }
        }
        DcField::Publisher => {
            if meta.publisher.is_none() {
                meta.publisher = Some(trimmed.to_string());
            }
        }
        DcField::Date => {
            if meta.date.is_none() {
                meta.date = Some(trimmed.to_string());
            }
        }
        DcField::Description => {
            if meta.description.is_none() {
                meta.description = Some(trimmed.to_string());
            }
        }
        DcField::Identifier => {
            if meta.identifier.is_none() {
                meta.identifier = Some(trimmed.to_string());
            }
        }
    }
}

fn record_manifest_item(
    e: &BytesStart<'_>,
    manifest: &mut HashMap<String, String>,
    decoder: quick_xml::Decoder,
) -> Result<()> {
    let id = get_attr_ignore_case(e, b"id", decoder)?;
    let href = get_attr_ignore_case(e, b"href", decoder)?;
    if let (Some(id), Some(href)) = (id, href)
        && !id.is_empty()
        && !href.is_empty()
    {
        manifest.insert(id, href);
    }
    Ok(())
}

fn record_spine_itemref(
    e: &BytesStart<'_>,
    spine: &mut Vec<String>,
    decoder: quick_xml::Decoder,
) -> Result<()> {
    if let Some(idref) = get_attr_ignore_case(e, b"idref", decoder)?
        && !idref.is_empty()
    {
        spine.push(idref);
    }
    Ok(())
}

fn local_name_eq_ignore_ascii_case(e: &BytesStart<'_>, expected: &[u8]) -> bool {
    e.local_name().as_ref().eq_ignore_ascii_case(expected)
}

fn get_attr_ignore_case(
    e: &BytesStart<'_>,
    target: &[u8],
    decoder: quick_xml::Decoder,
) -> Result<Option<String>> {
    for attr_res in e.attributes() {
        let attr = attr_res
            .map_err(|err| Error::Conversion(format!("malformed xml attribute in epub: {err}")))?;
        if attr.key.local_name().as_ref().eq_ignore_ascii_case(target) {
            let val = attr
                .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, decoder)
                .map_err(|err| Error::Conversion(format!("invalid xml entity in epub: {err}")))?;
            return Ok(Some(val.into_owned()));
        }
    }
    Ok(None)
}

fn format_metadata(meta: &EpubMetadata) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(ref title) = meta.title {
        lines.push(format!("**Title:** {title}"));
    }
    if !meta.authors.is_empty() {
        let authors = meta.authors.join(", ");
        lines.push(format!("**Authors:** {authors}"));
    }
    if let Some(ref language) = meta.language {
        lines.push(format!("**Language:** {language}"));
    }
    if let Some(ref publisher) = meta.publisher {
        lines.push(format!("**Publisher:** {publisher}"));
    }
    if let Some(ref date) = meta.date {
        lines.push(format!("**Date:** {date}"));
    }
    if let Some(ref description) = meta.description {
        lines.push(format!("**Description:** {description}"));
    }
    if let Some(ref identifier) = meta.identifier {
        lines.push(format!("**Identifier:** {identifier}"));
    }
    lines.join("\n")
}

/// Resolve an OPF manifest `href` relative to `base_dir` inside the EPUB archive.
///
/// Prefers the percent-decoded path (matching standard EPUB URIs such as
/// `chapter%202.xhtml` -> `OEBPS/chapter 2.xhtml`), falling back to the raw
/// literal `href` if the ZIP entry was stored encoded verbatim. Resolves
/// parent-relative `..` segments within the archive while rejecting traversal
/// above the archive root.
fn resolve_manifest_href<R: std::io::Read + std::io::Seek>(
    base_dir: &str,
    href: &str,
    zip_names: &HashSet<String>,
    archive: &BoundedZipArchive<R>,
) -> Option<ResolvedEntry> {
    let without_fragment = href.split('#').next().unwrap_or(href);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    if without_query.is_empty() {
        return None;
    }

    let decoded = percent_encoding::percent_decode_str(without_query)
        .decode_utf8_lossy()
        .into_owned();

    let mut candidates: Vec<String> = Vec::with_capacity(2);
    if let Some(norm) = normalize_relative_archive_path(base_dir, &decoded) {
        candidates.push(norm);
    }
    if decoded != without_query
        && let Some(norm) = normalize_relative_archive_path(base_dir, without_query)
        && !candidates.contains(&norm)
    {
        candidates.push(norm);
    }

    for candidate in &candidates {
        if zip_names.contains(candidate) {
            return Some(ResolvedEntry::Exact(candidate.clone()));
        }
    }
    for candidate in &candidates {
        if let Some(idx) = archive.find_entry_index_case_insensitive(candidate) {
            return Some(ResolvedEntry::Index(idx));
        }
    }
    None
}

fn normalize_relative_archive_path(base_dir: &str, relative: &str) -> Option<String> {
    if relative.contains('\0') {
        return None;
    }
    let replaced = relative.replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    if !replaced.starts_with('/') && !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() && seg != "." {
                stack.push(seg);
            }
        }
    }

    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            valid => stack.push(valid),
        }
    }

    if stack.is_empty() {
        return None;
    }
    Some(stack.join("/"))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};
    use std::time::Duration;

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn build_epub(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    struct MockHtmlConverter;

    impl Converter for MockHtmlConverter {
        fn accepts(&self, info: &StreamInfo) -> bool {
            info.extension.as_deref() == Some(".html")
                || info.mimetype_essence() == Some("text/html")
        }

        fn convert(
            &self,
            bytes: &[u8],
            _info: &StreamInfo,
            options: &ConversionOptions,
        ) -> Result<DocumentConverterResult> {
            let text = std::str::from_utf8(bytes).unwrap_or("");
            let body = text
                .split("<body>")
                .nth(1)
                .and_then(|rest| rest.split("</body>").next())
                .unwrap_or(text)
                .trim();
            let rendered = if options.keep_data_uris {
                body.replace("<p>", "").replace("</p>", "")
            } else {
                body.replace("<p>", "")
                    .replace("</p>", "")
                    .replace("base64,AAAA", "base64...")
            };
            Ok(DocumentConverterResult::new(rendered))
        }
    }

    #[test]
    fn parses_structured_dc_metadata_and_resolves_encoded_and_parent_hrefs() {
        let container = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
        let opf = br#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title><span>Structured</span> Title</dc:title>
    <dc:creator><name>Author 1</name></dc:creator>
    <dc:creator>Author 2</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher></dc:publisher>
  </metadata>
  <manifest>
    <item id="c1" href="chapter%201.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="../shared/chapter.xhtml" media-type="application/xhtml+xml"/>
    <item id="c3" href="literal%20name.xhtml" media-type="application/xhtml+xml"/>
    <item id="evil" href="../../etc/passwd" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="c1"/>
    <itemref idref="c2"/>
    <itemref idref="c3"/>
    <itemref idref="evil"/>
  </spine>
</package>"#;

        let epub = build_epub(&[
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", container),
            ("OEBPS/content.opf", opf),
            (
                "OEBPS/chapter 1.xhtml",
                b"<html><body><p>First</p></body></html>",
            ),
            (
                "shared/chapter.xhtml",
                b"<html><body><p>Shared</p></body></html>",
            ),
            (
                "OEBPS/literal%20name.xhtml",
                b"<html><body><p>Literal</p></body></html>",
            ),
        ]);

        let mut md = MarkItFast::new();
        md.register(Box::new(MockHtmlConverter));
        md.register(Box::new(EpubConverter));

        let res = md
            .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Structured Title"));
        assert_eq!(
            res.markdown,
            "**Title:** Structured Title\n**Authors:** Author 1, Author 2\n**Language:** en\n\nFirst\n\nShared\n\nLiteral"
        );
    }

    #[test]
    fn reads_container_and_package_documents_that_are_not_utf8() {
        fn utf16le(text: &str) -> Vec<u8> {
            let mut out = vec![0xFF, 0xFE];
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            out
        }
        let container = r#"<?xml version="1.0" encoding="UTF-16"?>
<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#;
        let opf = |encoding: &str| {
            format!(
                r#"<?xml version="1.0" encoding="{encoding}"?>
<package><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Café</dc:title></metadata>
<manifest><item id="c" href="c.xhtml"/></manifest>
<spine><itemref idref="c"/></spine></package>"#
            )
        };
        // Every character here is below U+0100, so each is one Latin-1 byte.
        let latin1: Vec<u8> = opf("ISO-8859-1")
            .chars()
            .map(|c| u8::try_from(c).unwrap())
            .collect();

        let mut md = MarkItFast::new();
        md.register(Box::new(MockHtmlConverter));
        md.register(Box::new(EpubConverter));

        for package in [utf16le(&opf("UTF-16")), latin1] {
            let epub = build_epub(&[
                ("META-INF/container.xml", &utf16le(container)),
                ("content.opf", &package),
                ("c.xhtml", b"<html><body>Chapter</body></html>"),
            ]);
            let res = md
                .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
                .unwrap();
            assert_eq!(res.title.as_deref(), Some("Café"));
            assert_eq!(res.markdown, "**Title:** Café\n\nChapter");
        }
    }

    #[test]
    fn resolves_a_repeated_spine_itemref_only_once() {
        // Resolving this href per itemref would process about 10 GB of path text.
        // Both parts stay under the 1 MiB compression-ratio grace size.
        let href = "./".repeat(250_000) + "missing.xhtml";
        let itemrefs = r#"<itemref idref="c"/>"#.repeat(20_000);
        let opf = format!(
            r#"<package><manifest><item id="c" href="{href}"/><item id="d" href="d.xhtml"/></manifest>
<spine>{itemrefs}<itemref idref="d"/><itemref idref="d"/></spine></package>"#
        );
        let epub = build_epub(&[
            (
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
            ),
            ("content.opf", opf.as_bytes()),
            ("d.xhtml", b"<html><body>Chapter</body></html>"),
        ]);

        let options = ConversionOptions::default().with_timeout(Duration::from_secs(30));
        let mut md = MarkItFast::with_options(options);
        md.register(Box::new(MockHtmlConverter));
        md.register(Box::new(EpubConverter));

        let res = md
            .convert_bytes(&epub, &StreamInfo::with_extension("epub"))
            .unwrap();
        assert_eq!(res.markdown, "Chapter\n\nChapter");
    }

    #[test]
    fn rejects_a_truncated_package_document() {
        // Cut between tags and inside a metadata value.
        for opf in [
            r#"<package><manifest><item id="c" href="c.xhtml"/></manifest><spine>"#,
            r#"<package><metadata><dc:title>Half a ti"#,
        ] {
            let epub = build_epub(&[
                (
                    "META-INF/container.xml",
                    br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
                ),
                ("content.opf", opf.as_bytes()),
            ]);

            let err = EpubConverter
                .convert(
                    &epub,
                    &StreamInfo::with_extension("epub"),
                    &ConversionOptions::default(),
                )
                .unwrap_err();
            assert!(
                matches!(&err, Error::Conversion(msg) if msg.contains("unclosed element")),
                "{opf}: {err}"
            );
        }
    }

    #[test]
    fn rejects_path_traversal_above_archive_root() {
        assert_eq!(
            normalize_relative_archive_path("OEBPS", "../shared/a.xhtml").as_deref(),
            Some("shared/a.xhtml")
        );
        assert_eq!(
            normalize_relative_archive_path("OEBPS", "../../etc/passwd"),
            None
        );
        assert_eq!(normalize_relative_archive_path("", "../etc/passwd"), None);
    }
}
