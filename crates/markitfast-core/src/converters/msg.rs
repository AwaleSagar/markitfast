//! Microsoft Outlook `.msg` (OLE / Compound File Binary) converter.
//!
//! Reads MAPI property streams directly via the pure-Rust `cfb` crate, supporting
//! both Unicode (`001F` UTF-16LE) and ANSI/codepage (`001E` via
//! `PR_MESSAGE_CODEPAGE` / `PR_INTERNET_CPID`) encodings, plus HTML body
//! delegation (`PR_HTML`) through [`ConversionContext::convert_nested`].

use std::collections::HashMap;
use std::io::Cursor;

use super::decode_windows_codepage;
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    ResourceTracker, Result, StreamInfo, read_bounded,
};

/// OLE Compound File Binary header signature.
const OLE_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Maximum directory entries scanned when sniffing or indexing an OLE container.
const MAX_DIR_ENTRIES: usize = 4096;

/// Top-level MAPI fixed-width property stream name.
const PROPERTIES_STREAM: &str = "__properties_version1.0";
/// Top-level `__properties_version1.0` header length in bytes.
const PROPERTIES_HEADER_SIZE: usize = 32;
/// Fixed-width property table record size in bytes.
const PROPERTY_ENTRY_SIZE: usize = 16;
/// MAPI property type `PT_LONG` (32-bit integer).
const PT_LONG: u32 = 0x0003;
/// `PidTagMessageCodepage` (`PR_MESSAGE_CODEPAGE`).
const PR_MESSAGE_CODEPAGE: u32 = 0x3FFD;
/// `PidTagInternetCodepage` (`PR_INTERNET_CPID`).
const PR_INTERNET_CPID: u32 = 0x3FDE;

/// `PR_SENDER_EMAIL_ADDRESS`
const TAG_SENDER: &str = "0c1f";
/// `PR_DISPLAY_TO`
const TAG_TO: &str = "0e04";
/// `PR_SUBJECT`
const TAG_SUBJECT: &str = "0037";
/// `PR_BODY`
const TAG_BODY: &str = "1000";
/// `PR_HTML`
const TAG_HTML: &str = "1013";

/// Converts Microsoft Outlook `.msg` email files to Markdown, matching
/// Microsoft MarkItDown's `OutlookMsgConverter`.
pub struct OutlookMsgConverter;

impl OutlookMsgConverter {
    fn is_outlook_ole(bytes: &[u8]) -> bool {
        if !bytes.starts_with(OLE_MAGIC) {
            return false;
        }
        let Ok(comp) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
            return false;
        };
        let mut has_properties = false;
        let mut has_recip = false;
        for entry in comp.walk().take(MAX_DIR_ENTRIES) {
            let name = entry.name();
            if name.starts_with("__substg1.0_") {
                return true;
            }
            if name == PROPERTIES_STREAM {
                has_properties = true;
            } else if name.starts_with("__recip_version1.0_") {
                has_recip = true;
            }
            if has_properties && has_recip {
                return true;
            }
        }
        false
    }
}

impl Converter for OutlookMsgConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".msg")
            || info
                .mimetype_essence()
                .is_some_and(|m| m.starts_with("application/vnd.ms-outlook"))
    }

    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        self.accepts(info) || Self::is_outlook_ole(bytes)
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
        ctx.check_timeout()?;
        if bytes.len() > ctx.options().max_input_bytes {
            return Err(Error::InputTooLarge {
                limit: ctx.options().max_input_bytes,
            });
        }
        if bytes.is_empty() {
            return Err(Error::Conversion("empty outlook msg input".into()));
        }

        let mut comp = cfb::CompoundFile::open(Cursor::new(bytes))
            .map_err(|e| Error::Conversion(format!("invalid outlook msg file: {e}")))?;

        // Bound any single stream read by the container size and configured limits so
        // cyclic or forged CFB FAT chains cannot amplify memory usage.
        let max_stream_bytes = bytes
            .len()
            .min(ctx.options().max_input_bytes)
            .min(ctx.tracker().max_member_bytes());

        // Index only direct children of the root storage so embedded attachments or
        // recipient storages never shadow top-level message properties.
        let root_streams = index_root_streams(&comp)?;

        let long_props = read_long_properties(&mut comp, &root_streams, max_stream_bytes, ctx)?;
        let message_cp = long_props.get(&PR_MESSAGE_CODEPAGE).copied();
        let internet_cp = long_props.get(&PR_INTERNET_CPID).copied();
        let header_cp = message_cp.or(internet_cp);
        let body_cp = internet_cp.or(message_cp);

        let from = read_string_property(
            &mut comp,
            &root_streams,
            TAG_SENDER,
            header_cp,
            max_stream_bytes,
            ctx,
        )?;
        let to = read_string_property(
            &mut comp,
            &root_streams,
            TAG_TO,
            header_cp,
            max_stream_bytes,
            ctx,
        )?;
        let subject = read_string_property(
            &mut comp,
            &root_streams,
            TAG_SUBJECT,
            header_cp,
            max_stream_bytes,
            ctx,
        )?;

        let mut body = read_string_property(
            &mut comp,
            &root_streams,
            TAG_BODY,
            body_cp,
            max_stream_bytes,
            ctx,
        )?;

        if body.is_none() {
            body =
                read_html_body_fallback(&mut comp, &root_streams, body_cp, max_stream_bytes, ctx)?;
        }

        let mut out = String::from("# Email Message\n\n");
        if let Some(ref val) = from {
            out.push_str("**From:** ");
            out.push_str(val);
            out.push('\n');
        }
        if let Some(ref val) = to {
            out.push_str("**To:** ");
            out.push_str(val);
            out.push('\n');
        }
        if let Some(ref val) = subject {
            out.push_str("**Subject:** ");
            out.push_str(val);
            out.push('\n');
        }

        out.push_str("\n## Content\n\n");
        if let Some(ref text) = body {
            out.push_str(text);
        }

        Ok(DocumentConverterResult::with_title(out.trim_end(), subject))
    }
}

fn index_root_streams(comp: &cfb::CompoundFile<Cursor<&[u8]>>) -> Result<HashMap<String, String>> {
    let entries = comp
        .read_storage("/")
        .map_err(|e| Error::Conversion(format!("failed to read msg root storage: {e}")))?;

    let mut map = HashMap::new();
    for entry in entries.take(MAX_DIR_ENTRIES) {
        if entry.is_stream() {
            let lower = entry.name().to_ascii_lowercase();
            let path = entry.path().to_string_lossy().into_owned();
            map.entry(lower).or_insert(path);
        }
    }
    Ok(map)
}

fn read_stream_bytes(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    root_streams: &HashMap<String, String>,
    lower_name: &str,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<Option<Vec<u8>>> {
    ctx.check_timeout()?;
    let Some(path) = root_streams.get(lower_name) else {
        return Ok(None);
    };
    let Ok(stream) = comp.open_stream(path) else {
        return Ok(None);
    };
    match read_bounded(stream, max_stream_bytes) {
        Ok(data) => Ok(Some(data)),
        Err(err) if err.is_terminal() => Err(err),
        Err(_) => Ok(None),
    }
}

fn read_long_properties(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    root_streams: &HashMap<String, String>,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<HashMap<u32, u32>> {
    let mut props = HashMap::new();
    let Some(data) =
        read_stream_bytes(comp, root_streams, PROPERTIES_STREAM, max_stream_bytes, ctx)?
    else {
        return Ok(props);
    };

    let mut offset = PROPERTIES_HEADER_SIZE;
    while let Some(entry) = data.get(offset..offset + PROPERTY_ENTRY_SIZE) {
        offset += PROPERTY_ENTRY_SIZE;
        let Some(tag_bytes) = entry.get(0..4).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
            break;
        };
        let Some(val_bytes) = entry.get(8..12).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
            break;
        };
        let tag = u32::from_le_bytes(tag_bytes);
        let value = u32::from_le_bytes(val_bytes);
        if (tag & 0xFFFF) == PT_LONG {
            props.insert(tag >> 16, value);
        }
    }
    Ok(props)
}

fn read_string_property(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    root_streams: &HashMap<String, String>,
    tag_hex: &str,
    codepage: Option<u32>,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<Option<String>> {
    let unicode_name = format!("__substg1.0_{tag_hex}001f");
    if let Some(raw) = read_stream_bytes(comp, root_streams, &unicode_name, max_stream_bytes, ctx)?
    {
        if let Some(decoded) = decode_unicode_stream(&raw) {
            return Ok(Some(decoded));
        }
    }

    let ansi_name = format!("__substg1.0_{tag_hex}001e");
    if let Some(raw) = read_stream_bytes(comp, root_streams, &ansi_name, max_stream_bytes, ctx)? {
        return Ok(decode_ansi_stream(&raw, codepage));
    }

    Ok(None)
}

fn read_html_body_fallback(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    root_streams: &HashMap<String, String>,
    body_cp: Option<u32>,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<Option<String>> {
    let html_utf8 = if let Some(raw) = read_stream_bytes(
        comp,
        root_streams,
        &format!("__substg1.0_{TAG_HTML}0102"),
        max_stream_bytes,
        ctx,
    )? {
        let trimmed = strip_trailing_nuls(&raw);
        if trimmed.is_empty() {
            None
        } else if std::str::from_utf8(trimmed).is_ok() {
            Some(trimmed.to_vec())
        } else {
            decode_ansi_stream(trimmed, body_cp).map(String::into_bytes)
        }
    } else {
        read_string_property(comp, root_streams, TAG_HTML, body_cp, max_stream_bytes, ctx)?
            .map(String::into_bytes)
    };

    let Some(html_bytes) = html_utf8 else {
        return Ok(None);
    };

    let html_info = StreamInfo {
        extension: Some(".html".into()),
        mimetype: Some("text/html".into()),
        charset: Some("utf-8".into()),
        ..Default::default()
    };

    match ctx.convert_nested(&html_bytes, &html_info) {
        Ok(res) => {
            let trimmed = res.markdown.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(err) if err.is_terminal() => Err(err),
        Err(_) => Ok(None),
    }
}

fn strip_trailing_nuls(mut data: &[u8]) -> &[u8] {
    while let Some(rest) = data.strip_suffix(&[0]) {
        data = rest;
    }
    data
}

fn decode_unicode_stream(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.len() % 2 == 0 {
        let (cow, had_errors) = encoding_rs::UTF_16LE.decode_without_bom_handling(raw);
        if !had_errors {
            let cleaned = cow.trim_end_matches('\0').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
            return None;
        }
    }

    let trimmed = strip_trailing_nuls(raw);
    if trimmed.is_empty() {
        return None;
    }
    let fallback = String::from_utf8_lossy(trimmed);
    let cleaned = fallback.trim_end_matches('\0').trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn decode_ansi_stream(raw: &[u8], codepage: Option<u32>) -> Option<String> {
    let data = strip_trailing_nuls(raw);
    if data.is_empty() {
        return None;
    }

    if let Some(cp) = codepage {
        if let Some(decoded) = try_decode_with_codepage(data, cp) {
            let cleaned = decoded.trim_end_matches('\0').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
            return None;
        }
    }

    // Fallback when code page is absent, unknown, or contradicted by the bytes:
    // accept valid UTF-8 first, otherwise decode as CP1252.
    if let Ok(utf8) = std::str::from_utf8(data) {
        let cleaned = utf8.trim_end_matches('\0').trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
        return None;
    }

    let fallback = decode_windows_codepage(data, 1252);
    let cleaned = fallback.trim_end_matches('\0').trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn try_decode_with_codepage(data: &[u8], cp: u32) -> Option<String> {
    match cp {
        0 => None,
        // US-ASCII: reject bytes >= 0x80 so contradicted declarations fall back cleanly.
        20127 => {
            if data.is_ascii() {
                std::str::from_utf8(data).ok().map(str::to_string)
            } else {
                None
            }
        }
        // UTF-8
        65001 => std::str::from_utf8(data).ok().map(str::to_string),
        // ISO-2022-JP variants including CP 50221 (ESC ( I) and CP 50222 (SO/SI Katakana).
        50220..=50222 => {
            let normalized = normalize_iso2022_jp_so_si(data);
            let (cow, had_errors) =
                encoding_rs::ISO_2022_JP.decode_without_bom_handling(&normalized);
            if had_errors {
                None
            } else {
                Some(cow.into_owned())
            }
        }
        other => {
            let cp16 = u16::try_from(other).ok()?;
            let enc = codepage::to_encoding(cp16)?;
            let (_probe, had_errors) = enc.decode_without_bom_handling(data);
            if had_errors {
                return None;
            }
            Some(decode_windows_codepage(data, cp16))
        }
    }
}

/// Normalize CP 50222 Shift-Out (`0x0E`) / Shift-In (`0x0F`) halfwidth Katakana
/// shifts into standard `ESC ( I` / restored escape sequences for `ISO_2022_JP`.
fn normalize_iso2022_jp_so_si(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut mode: &[u8] = b"\x1b(B";
    let mut i = 0;

    while let Some(&b) = data.get(i) {
        if b == 0x0E {
            out.extend_from_slice(b"\x1b(I");
            i += 1;
        } else if b == 0x0F {
            out.extend_from_slice(mode);
            i += 1;
        } else if b == 0x1B {
            let matched = match (data.get(i + 1), data.get(i + 2), data.get(i + 3)) {
                (Some(b'('), Some(b'B' | b'J' | b'I'), _) => data.get(i..i + 3),
                (Some(b'$'), Some(b'@' | b'B'), _) => data.get(i..i + 3),
                (Some(b'$'), Some(b'('), Some(b'D')) => data.get(i..i + 4),
                _ => None,
            };
            if let Some(seq) = matched {
                mode = seq;
                out.extend_from_slice(seq);
                i += seq.len();
            } else {
                out.push(b);
                i += 1;
            }
        } else {
            out.push(b);
            i += 1;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn build_msg(streams: &[(&str, &[u8])]) -> Vec<u8> {
        let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        for (name, data) in streams {
            let mut s = comp.create_stream(name).unwrap();
            s.write_all(data).unwrap();
        }
        comp.into_inner().into_inner()
    }

    fn properties_bytes(pairs: &[(u32, u32)]) -> Vec<u8> {
        let mut buf = vec![0u8; PROPERTIES_HEADER_SIZE];
        for &(prop_id, val) in pairs {
            let tag = (prop_id << 16) | PT_LONG;
            buf.extend_from_slice(&tag.to_le_bytes());
            buf.extend_from_slice(&0x0000_0006u32.to_le_bytes());
            buf.extend_from_slice(&val.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
        }
        buf
    }

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn converts_unicode_msg_with_headers_and_body() {
        let from = utf16le("alice@example.com");
        let to = utf16le("bob@example.com");
        let subj = utf16le("Hello World");
        let body = utf16le("Line 1\nLine 2");
        let raw = build_msg(&[
            ("__properties_version1.0", &properties_bytes(&[])),
            ("__substg1.0_0C1F001F", &from),
            ("__substg1.0_0E04001F", &to),
            ("__substg1.0_0037001F", &subj),
            ("__substg1.0_1000001F", &body),
        ]);

        let res = OutlookMsgConverter
            .convert(
                &raw,
                &StreamInfo::with_extension("msg"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Hello World"));
        assert_eq!(
            res.markdown,
            "# Email Message\n\n**From:** alice@example.com\n**To:** bob@example.com\n**Subject:** Hello World\n\n## Content\n\nLine 1\nLine 2"
        );
    }

    #[test]
    fn decodes_cp1252_and_cp1251_ansi_properties() {
        let props = properties_bytes(&[(PR_MESSAGE_CODEPAGE, 1252), (PR_INTERNET_CPID, 1251)]);
        // "Résumé" in CP1252 with trailing NUL.
        let subj = b"R\xe9sum\xe9\x00";
        // "Привет" in CP1251 with trailing NUL.
        let body = b"\xcf\xf0\xe8\xe2\xe5\xf2\x00";
        let raw = build_msg(&[
            ("__properties_version1.0", &props),
            ("__substg1.0_0037001E", subj),
            ("__substg1.0_1000001E", body),
        ]);

        let res = OutlookMsgConverter
            .convert(
                &raw,
                &StreamInfo::with_extension("msg"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("R\u{00E9}sum\u{00E9}"));
        assert!(
            res.markdown
                .contains("\u{041F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}")
        );
    }

    #[test]
    fn delegates_html_body_when_plain_body_absent() {
        struct MockHtml;
        impl Converter for MockHtml {
            fn accepts(&self, info: &StreamInfo) -> bool {
                info.extension.as_deref() == Some(".html")
            }
            fn convert(
                &self,
                bytes: &[u8],
                _info: &StreamInfo,
                _options: &ConversionOptions,
            ) -> Result<DocumentConverterResult> {
                let s = std::str::from_utf8(bytes).unwrap_or("");
                Ok(DocumentConverterResult::new(
                    s.replace("<b>", "**").replace("</b>", "**"),
                ))
            }
        }

        let subj = utf16le("HTML Only");
        let raw = build_msg(&[
            ("__properties_version1.0", &properties_bytes(&[])),
            ("__substg1.0_0037001F", &subj),
            ("__substg1.0_10130102", b"<b>Important</b> notice\x00"),
        ]);

        let mut md = MarkItFast::new();
        md.register(Box::new(MockHtml));
        md.register(Box::new(OutlookMsgConverter));
        let res = md
            .convert_bytes(&raw, &StreamInfo::with_extension("msg"))
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("HTML Only"));
        assert_eq!(
            res.markdown,
            "# Email Message\n\n**Subject:** HTML Only\n\n## Content\n\n**Important** notice"
        );
    }

    #[test]
    fn rejects_empty_and_malformed_msg() {
        assert!(
            OutlookMsgConverter
                .convert(
                    b"",
                    &StreamInfo::with_extension("msg"),
                    &ConversionOptions::default(),
                )
                .is_err()
        );
        assert!(
            OutlookMsgConverter
                .convert(
                    b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1corrupt",
                    &StreamInfo::with_extension("msg"),
                    &ConversionOptions::default(),
                )
                .is_err()
        );
    }
}
