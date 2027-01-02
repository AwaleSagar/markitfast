//! Package and XML helpers shared by the OOXML converters (DOCX and PPTX).

use std::collections::HashMap;

use quick_xml::Reader as XmlReader;
use quick_xml::events::{BytesStart, Event};

use crate::archive::sanitize_archive_path;
use crate::{Error, Result};

/// Relationship entry parsed from an OOXML `.rels` file.
#[derive(Debug, Clone)]
pub(super) struct Relationship {
    pub(super) rel_type: String,
    pub(super) target: String,
    pub(super) is_external: bool,
}

/// Parsed `[Content_Types].xml` lookup tables.
#[derive(Debug, Default)]
pub(super) struct ContentTypes {
    defaults: HashMap<String, String>,
    overrides: HashMap<String, String>,
}

impl ContentTypes {
    /// MIME type of a part: its override, its extension default, or an image guess.
    pub(super) fn mime_for_path(&self, archive_path: &str) -> String {
        let lower_part = format!(
            "/{}",
            archive_path.trim_start_matches('/').to_ascii_lowercase()
        );
        if let Some(mime) = self.overrides.get(&lower_part) {
            return mime.clone();
        }
        if let Some((_, ext)) = archive_path.rsplit_once('.') {
            let ext_lower = ext.to_ascii_lowercase();
            if let Some(mime) = self.defaults.get(&ext_lower) {
                return mime.clone();
            }
            return fallback_image_mime(&ext_lower).to_string();
        }
        "application/octet-stream".into()
    }
}

fn fallback_image_mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "emf" => "image/x-emf",
        "wmf" => "image/x-wmf",
        _ => "application/octet-stream",
    }
}

/// Parse `[Content_Types].xml`, keeping whatever precedes any malformed XML.
pub(super) fn parse_content_types(bytes: &[u8]) -> ContentTypes {
    let mut ct = ContentTypes::default();
    let mut reader = XmlReader::from_reader(bytes);

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"Default" {
                    if let (Some(ext), Some(mime)) =
                        (attr_str(e, b"Extension"), attr_str(e, b"ContentType"))
                    {
                        ct.defaults.insert(ext.to_ascii_lowercase(), mime);
                    }
                } else if local.as_ref() == b"Override"
                    && let (Some(part), Some(mime)) =
                        (attr_str(e, b"PartName"), attr_str(e, b"ContentType"))
                {
                    ct.overrides.insert(part.to_ascii_lowercase(), mime);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    ct
}

/// Parse a `.rels` part into relationships keyed by id.
pub(super) fn parse_relationships(bytes: &[u8]) -> HashMap<String, Relationship> {
    let mut map = HashMap::new();
    let mut reader = XmlReader::from_reader(bytes);

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    let id = attr_str(e, b"Id");
                    let target = attr_str(e, b"Target");
                    let rel_type = attr_str(e, b"Type").unwrap_or_default();
                    let is_external = attr_str(e, b"TargetMode")
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"));
                    if let (Some(id), Some(target)) = (id, target) {
                        map.insert(
                            id,
                            Relationship {
                                rel_type,
                                target,
                                is_external,
                            },
                        );
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    map
}

/// Path of the `.rels` part that belongs to `part_path`.
pub(super) fn rels_path_for(part_path: &str) -> String {
    let trimmed = part_path.trim_start_matches('/');
    match trimmed.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{trimmed}.rels"),
    }
}

/// Resolve a relationship target against its source part, rejecting escapes
/// above the package root.
pub(super) fn resolve_ooxml_target(base_part: &str, target: &str) -> Option<String> {
    let target_norm = target.replace('\\', "/");
    if let Some(stripped) = target_norm.strip_prefix('/') {
        return sanitize_archive_path(stripped);
    }

    let mut stack: Vec<&str> = Vec::new();
    if let Some((dir, _)) = base_part.trim_start_matches('/').rsplit_once('/') {
        for seg in dir.split('/') {
            if !seg.is_empty() && seg != "." {
                stack.push(seg);
            }
        }
    }
    for seg in target_norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return None;
    }
    let joined = stack.join("/");
    sanitize_archive_path(&joined)
}

/// Trim leading and trailing whitespace without reallocating.
pub(super) fn trim_string_in_place(s: &mut String) {
    let trimmed_end_len = s.trim_end().len();
    s.truncate(trimmed_end_len);
    let leading = s.len().saturating_sub(s.trim_start().len());
    if leading > 0 {
        s.drain(..leading);
    }
}

/// Consume events up to the end tag matching an already-read `target_local` start.
pub(super) fn skip_element(reader: &mut XmlReader<&[u8]>, target_local: &[u8]) -> Result<()> {
    let mut depth: usize = 1;
    while depth > 0 {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.local_name().as_ref() == target_local {
                    depth += 1;
                }
            }
            Ok(Event::End(ref e)) => {
                if e.local_name().as_ref() == target_local {
                    depth -= 1;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Conversion(format!("malformed xml: {e}"))),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// Unescape a raw attribute value, keeping it as written if it is malformed.
fn decode_attr_value(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    quick_xml::escape::unescape(&text)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| text.into_owned())
}

/// Value of the attribute whose qualified name is `key`.
pub(super) fn attr_str(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    None
}

/// Value of the first attribute whose local name is `local`, whatever its prefix.
pub(super) fn attr_by_local(e: &BytesStart<'_>, local: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == local {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    None
}

/// Value of the relationship id attribute: `r:id`, or `id` under any other prefix.
pub(super) fn attr_rel_id(e: &BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        if key == b"r:id" || (key.contains(&b':') && attr.key.local_name().as_ref() == b"id") {
            return Some(decode_attr_value(attr.value.as_ref()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relationship_id_needs_a_prefix() {
        let element = |xml| BytesStart::from_content(xml, 1);
        let both = element(r#"p id="256" r:id="rId&amp;2""#);
        assert_eq!(attr_rel_id(&both).as_deref(), Some("rId&2"));
        let other_prefix = element(r#"p rel:id="rId3""#);
        assert_eq!(attr_rel_id(&other_prefix).as_deref(), Some("rId3"));
        assert_eq!(attr_rel_id(&element(r#"p id="256""#)), None);
    }

    #[test]
    fn reads_relationships_and_content_types() {
        let rels = parse_relationships(
            b"<Relationships><Relationship Id=\"rId1\" Type=\"t/image\" Target=\"a&amp;b.png\"/>\
              <Relationship Id=\"rId2\" Target=\"http://x\" TargetMode=\"external\"/>\
              <Relationship Id=\"rId3\"/></Relationships>",
        );
        assert_eq!(rels.len(), 2);
        assert_eq!(rels["rId1"].target, "a&b.png");
        assert!(!rels["rId1"].is_external);
        assert!(rels["rId2"].is_external);
        assert_eq!(rels["rId2"].rel_type, "");

        let types = parse_content_types(
            b"<Types><Default Extension=\"BIN\" ContentType=\"image/x-default\"/>\
              <Override PartName=\"/word/Media/a.bin\" ContentType=\"image/x-override\"/></Types>",
        );
        assert_eq!(types.mime_for_path("word/media/A.bin"), "image/x-override");
        assert_eq!(types.mime_for_path("word/media/b.bin"), "image/x-default");
        assert_eq!(types.mime_for_path("word/media/c.JPG"), "image/jpeg");
        assert_eq!(
            types.mime_for_path("word/media/none"),
            "application/octet-stream"
        );
    }
}
