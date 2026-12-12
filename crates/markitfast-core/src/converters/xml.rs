//! Generic XML converter for non-RSS/Atom XML documents.

use quick_xml::Reader;
use quick_xml::events::Event;

use super::decode_text;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// Maximum XML element nesting depth allowed during validation.
const MAX_XML_DEPTH: u32 = 512;

/// Generic XML converter for non-feed XML documents.
///
/// Declines RSS and Atom feeds (which are handled by [`super::RssConverter`]),
/// validates XML well-formedness via `quick-xml`, and returns valid XML verbatim
/// matching Microsoft MarkItDown `v0.1.10`.
pub struct XmlConverter;

impl Converter for XmlConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".xml")
            || info
                .mimetype_essence()
                .is_some_and(|mime| mime == "application/xml" || mime == "text/xml")
    }

    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        self.accepts(info) && !super::rss::is_feed_bytes(bytes, info)
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let text = decode_text(bytes, info.charset.as_deref())?;
        if text.trim().is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        validate_xml(&text)?;
        Ok(DocumentConverterResult::new(text))
    }
}

fn validate_xml(text: &str) -> Result<()> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_end_names = true;

    let mut depth: u32 = 0;
    let mut has_root = false;
    let mut root_closed = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if root_closed {
                    return Err(Error::Conversion(
                        "invalid XML: multiple root elements".into(),
                    ));
                }
                for attr in e.attributes() {
                    let _ = attr.map_err(|err| {
                        Error::Conversion(format!("invalid XML attribute: {err}"))
                    })?;
                }
                has_root = true;
                depth = depth.saturating_add(1);
                if depth > MAX_XML_DEPTH {
                    return Err(Error::NestingDepthExceeded {
                        limit: MAX_XML_DEPTH,
                    });
                }
            }
            Ok(Event::Empty(ref e)) => {
                if root_closed {
                    return Err(Error::Conversion(
                        "invalid XML: multiple root elements".into(),
                    ));
                }
                for attr in e.attributes() {
                    let _ = attr.map_err(|err| {
                        Error::Conversion(format!("invalid XML attribute: {err}"))
                    })?;
                }
                if depth == 0 {
                    has_root = true;
                    root_closed = true;
                }
            }
            Ok(Event::End(_)) => {
                let Some(next) = depth.checked_sub(1) else {
                    return Err(Error::Conversion(
                        "invalid XML: unexpected closing tag".into(),
                    ));
                };
                depth = next;
                if depth == 0 {
                    root_closed = true;
                }
            }
            Ok(Event::GeneralRef(_)) if depth == 0 => {
                return Err(Error::Conversion(
                    "invalid XML: reference outside root element".into(),
                ));
            }
            Ok(Event::Text(ref t)) => {
                if depth == 0 && !t.iter().all(u8::is_ascii_whitespace) {
                    return Err(Error::Conversion(
                        "invalid XML: character data outside root element".into(),
                    ));
                }
            }
            Ok(Event::CData(_)) => {
                if depth == 0 {
                    return Err(Error::Conversion(
                        "invalid XML: CDATA section outside root element".into(),
                    ));
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => {
                return Err(Error::Conversion(format!("invalid XML: {err}")));
            }
        }
    }

    if !has_root {
        return Err(Error::Conversion(
            "invalid XML: missing root element".into(),
        ));
    }
    if depth != 0 {
        return Err(Error::Conversion("invalid XML: unclosed element".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_generic_xml_and_declines_feeds() {
        let xml = b"<?xml version=\"1.0\"?><catalog><book/></catalog>";
        let rss = b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel/></rss>";
        let atom =
            b"<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\"><entry/></feed>";
        let info = StreamInfo::with_extension("xml");

        assert!(XmlConverter.accepts_bytes(xml, &info));
        assert!(!XmlConverter.accepts_bytes(rss, &info));
        assert!(!XmlConverter.accepts_bytes(atom, &info));
    }

    #[test]
    fn preserves_valid_xml_and_rejects_malformed_xml() {
        let opts = ConversionOptions::default();
        let valid = "<?xml version=\"1.0\"?>\n<catalog><book id=\"1\">Ada</book></catalog>\n";
        let res = XmlConverter
            .convert(valid.as_bytes(), &StreamInfo::with_extension("xml"), &opts)
            .unwrap();
        assert_eq!(res.markdown, valid);

        let empty = XmlConverter
            .convert(b"", &StreamInfo::with_extension("xml"), &opts)
            .unwrap();
        assert_eq!(empty.markdown, "");

        let mismatched = XmlConverter
            .convert(
                b"<catalog><book><unclosed></catalog>",
                &StreamInfo::with_extension("xml"),
                &opts,
            )
            .unwrap_err();
        assert!(matches!(mismatched, Error::Conversion(_)));

        let multi_root = XmlConverter
            .convert(b"<a/><b/>", &StreamInfo::with_extension("xml"), &opts)
            .unwrap_err();
        assert!(matches!(multi_root, Error::Conversion(_)));
    }
}
