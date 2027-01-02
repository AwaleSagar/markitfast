//! Microsoft Outlook `.msg` (OLE / Compound File Binary) converter.
//!
//! Reads MAPI property streams directly via the pure-Rust `cfb` crate, supporting
//! both Unicode (`001F` UTF-16LE) and ANSI/codepage (`001E` via
//! `PR_MESSAGE_CODEPAGE` / `PR_INTERNET_CPID`) encodings, plus HTML body
//! delegation (`PR_HTML`) through [`ConversionContext::convert_nested`].
//!
//! [`ConversionOptions::email_details`] adds Cc, Bcc, the date and attachment
//! names, which `markitdown` does not print, and shows Exchange senders by SMTP
//! address. A missing sender address is filled from the SMTP address or the sender
//! name. Hidden attachments, such as signature logos, are marked `(hidden)`.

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
/// `__properties_version1.0` header length in attachment storages.
const ATTACHMENT_PROPERTIES_HEADER_SIZE: usize = 8;
/// Fixed-width property table record size in bytes.
const PROPERTY_ENTRY_SIZE: usize = 16;
/// MAPI property type `PT_LONG` (32-bit integer).
const PT_LONG: u32 = 0x0003;
/// MAPI property type `PT_BOOLEAN`.
const PT_BOOLEAN: u32 = 0x000B;
/// `PidTagAttachmentHidden`, set on inline images such as signature logos.
const PR_ATTACHMENT_HIDDEN: u32 = 0x7FFE;
/// MAPI property type `PT_SYSTIME` (64-bit `FILETIME`).
const PT_SYSTIME: u32 = 0x0040;
/// `PidTagClientSubmitTime`
const PR_CLIENT_SUBMIT_TIME: u32 = 0x0039;
/// `PidTagMessageDeliveryTime`
const PR_MESSAGE_DELIVERY_TIME: u32 = 0x0E06;
/// `PidTagMessageCodepage` (`PR_MESSAGE_CODEPAGE`).
const PR_MESSAGE_CODEPAGE: u32 = 0x3FFD;
/// `PidTagInternetCodepage` (`PR_INTERNET_CPID`).
const PR_INTERNET_CPID: u32 = 0x3FDE;

/// `PR_SENDER_EMAIL_ADDRESS`
const TAG_SENDER: &str = "0c1f";
/// `PidTagSenderName`
const TAG_SENDER_NAME: &str = "0c1a";
/// `PidTagSenderSmtpAddress`
const TAG_SENDER_SMTP: &str = "5d01";
/// `PR_DISPLAY_TO`
const TAG_TO: &str = "0e04";
/// `PR_SUBJECT`
const TAG_SUBJECT: &str = "0037";
/// `PR_BODY`
const TAG_BODY: &str = "1000";
/// `PR_HTML`
const TAG_HTML: &str = "1013";
/// `PR_DISPLAY_BCC`
const TAG_BCC: &str = "0e02";
/// `PR_DISPLAY_CC`
const TAG_CC: &str = "0e03";
/// `PR_ATTACH_LONG_FILENAME`, `PR_ATTACH_FILENAME` and `PR_DISPLAY_NAME`, best first.
const ATTACHMENT_NAME_TAGS: [&str; 3] = ["3707", "3704", "3001"];
/// Lower-case name prefix of the storage holding one attachment.
const ATTACHMENT_PREFIX: &str = "__attach_version1.0_";
/// Attachment name streams longer than this are ignored.
const MAX_ATTACHMENT_NAME_BYTES: u64 = 4096;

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
        let root_streams = index_streams(&comp, "/", u64::MAX)?;

        let fixed = read_fixed_properties(
            &mut comp,
            &root_streams,
            PROPERTIES_HEADER_SIZE,
            max_stream_bytes,
            ctx,
        )?;
        // A `PT_LONG` occupies the low 32 bits of the 8-byte value.
        let long = |id: u32| {
            fixed
                .get(&((id << 16) | PT_LONG))
                .and_then(|&v| u32::try_from(v & u64::from(u32::MAX)).ok())
        };
        let message_cp = long(PR_MESSAGE_CODEPAGE);
        let internet_cp = long(PR_INTERNET_CPID);
        let header_cp = message_cp.or(internet_cp);
        let body_cp = internet_cp.or(message_cp);

        let mut from = read_string_property(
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

        let (mut cc, mut bcc, mut date, mut attachments) = (None, None, None, Vec::new());
        if ctx.options().email_details {
            // Exchange senders are stored as X.500 names (`/O=.../CN=...`), and some
            // messages have no sender address at all.
            let tags: &[&str] = match from.as_deref() {
                None => &[TAG_SENDER_SMTP, TAG_SENDER_NAME],
                Some(v) if v.starts_with('/') => &[TAG_SENDER_SMTP],
                Some(_) => &[],
            };
            for tag in tags {
                if let Some(sender) = read_string_property(
                    &mut comp,
                    &root_streams,
                    tag,
                    header_cp,
                    max_stream_bytes,
                    ctx,
                )? {
                    from = Some(single_line(&sender));
                    break;
                }
            }
            cc = read_string_property(
                &mut comp,
                &root_streams,
                TAG_CC,
                header_cp,
                max_stream_bytes,
                ctx,
            )?
            .map(|v| single_line(&v));
            // Sent items and drafts keep their blind-copy recipients.
            bcc = read_string_property(
                &mut comp,
                &root_streams,
                TAG_BCC,
                header_cp,
                max_stream_bytes,
                ctx,
            )?
            .map(|v| single_line(&v));
            date = [PR_CLIENT_SUBMIT_TIME, PR_MESSAGE_DELIVERY_TIME]
                .iter()
                .find_map(|&id| format_filetime(*fixed.get(&((id << 16) | PT_SYSTIME))?));
            attachments = read_attachment_names(&mut comp, header_cp, max_stream_bytes, ctx)?;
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
        if let Some(ref val) = cc {
            out.push_str("**Cc:** ");
            out.push_str(val);
            out.push('\n');
        }
        if let Some(ref val) = bcc {
            out.push_str("**Bcc:** ");
            out.push_str(val);
            out.push('\n');
        }
        if let Some(ref val) = subject {
            out.push_str("**Subject:** ");
            out.push_str(val);
            out.push('\n');
        }
        if let Some(ref val) = date {
            out.push_str("**Date:** ");
            out.push_str(val);
            out.push('\n');
        }
        if !attachments.is_empty() {
            out.push_str("\n## Attachments\n\n");
            for name in &attachments {
                out.push_str("- ");
                out.push_str(name);
                out.push('\n');
            }
        }

        out.push_str("\n## Content\n\n");
        if let Some(ref text) = body {
            out.push_str(text);
        }

        Ok(DocumentConverterResult::with_title(out.trim_end(), subject))
    }
}

/// Map the lower-cased names of the streams directly inside `storage` to their
/// paths, leaving out streams longer than `max_len`.
fn index_streams(
    comp: &cfb::CompoundFile<Cursor<&[u8]>>,
    storage: &str,
    max_len: u64,
) -> Result<HashMap<String, String>> {
    let entries = comp
        .read_storage(storage)
        .map_err(|e| Error::Conversion(format!("failed to read msg storage: {e}")))?;

    let mut map = HashMap::new();
    for entry in entries.take(MAX_DIR_ENTRIES) {
        if entry.is_stream() && entry.len() <= max_len {
            let lower = entry.name().to_ascii_lowercase();
            let path = entry.path().to_string_lossy().into_owned();
            map.entry(lower).or_insert(path);
        }
    }
    Ok(map)
}

/// One name per attachment storage, in storage order.
fn read_attachment_names(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    codepage: Option<u32>,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<Vec<String>> {
    let storages: Vec<String> = comp
        .read_storage("/")
        .map_err(|e| Error::Conversion(format!("failed to read msg root storage: {e}")))?
        .take(MAX_DIR_ENTRIES)
        .filter(|entry| {
            entry.is_storage()
                && entry
                    .name()
                    .to_ascii_lowercase()
                    .starts_with(ATTACHMENT_PREFIX)
        })
        .map(|entry| entry.path().to_string_lossy().into_owned())
        .collect();

    let mut names = Vec::with_capacity(storages.len());
    for storage in storages {
        ctx.check_timeout()?;
        let streams = index_streams(comp, &storage, MAX_ATTACHMENT_NAME_BYTES)?;
        let mut name = None;
        for tag in ATTACHMENT_NAME_TAGS {
            name = read_string_property(comp, &streams, tag, codepage, max_stream_bytes, ctx)?
                .map(|v| single_line(&v))
                .filter(|v| !v.is_empty());
            if name.is_some() {
                break;
            }
        }
        let mut name = name.unwrap_or_else(|| "(unnamed attachment)".to_string());
        let fixed = read_fixed_properties(
            comp,
            &streams,
            ATTACHMENT_PROPERTIES_HEADER_SIZE,
            max_stream_bytes,
            ctx,
        )?;
        // A `PT_BOOLEAN` occupies the low 16 bits of the 8-byte value.
        if fixed
            .get(&((PR_ATTACHMENT_HIDDEN << 16) | PT_BOOLEAN))
            .is_some_and(|&v| v & 0xFFFF != 0)
        {
            name.push_str(" (hidden)");
        }
        names.push(name);
    }
    Ok(names)
}

/// Collapse line breaks and other control characters so a value stays on one line.
fn single_line(value: &str) -> String {
    value
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format a `FILETIME` (100 ns ticks since 1601-01-01 UTC), or `None` when it is
/// unset or past the year 9999.
fn format_filetime(ticks: u64) -> Option<String> {
    if ticks == 0 {
        return None;
    }
    let seconds = ticks / 10_000_000;
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);

    // Howard Hinnant's `civil_from_days`, counting from 0000-03-01.
    let days = seconds / 86_400 + 584_694;
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);

    (year <= 9999)
        .then(|| format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC"))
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

/// Read the fixed-width property table, keyed by full property tag.
fn read_fixed_properties(
    comp: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    root_streams: &HashMap<String, String>,
    header_size: usize,
    max_stream_bytes: usize,
    ctx: &ConversionContext<'_>,
) -> Result<HashMap<u32, u64>> {
    let mut props = HashMap::new();
    let Some(data) =
        read_stream_bytes(comp, root_streams, PROPERTIES_STREAM, max_stream_bytes, ctx)?
    else {
        return Ok(props);
    };

    let mut offset = header_size;
    while let Some(entry) = data.get(offset..offset + PROPERTY_ENTRY_SIZE) {
        offset += PROPERTY_ENTRY_SIZE;
        let Some(tag_bytes) = entry.get(0..4).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
            break;
        };
        let Some(val_bytes) = entry.get(8..16).and_then(|s| <[u8; 8]>::try_from(s).ok()) else {
            break;
        };
        props.insert(u32::from_le_bytes(tag_bytes), u64::from_le_bytes(val_bytes));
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
        && let Some(decoded) = decode_unicode_stream(&raw)
    {
        return Ok(Some(decoded));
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
        } else if !matches!(body_cp, Some(50220..=50222)) && std::str::from_utf8(trimmed).is_ok() {
            // ISO-2022-JP is excluded above: it is 7-bit, so it passes as UTF-8.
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
    if raw.len().is_multiple_of(2) {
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

    if let Some(cp) = codepage
        && let Some(decoded) = try_decode_with_codepage(data, cp)
    {
        let cleaned = decoded.trim_end_matches('\0').trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
        return None;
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
            let (decoded, had_errors) = enc.decode_without_bom_handling(data);
            if had_errors {
                return None;
            }
            // A byte-order mark overrides the declared code page. Without one the
            // first decode is already the result, so do not decode a second time.
            if encoding_rs::Encoding::for_bom(data).is_some() {
                return Some(decode_windows_codepage(data, cp16));
            }
            Some(decoded.into_owned())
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
    fn byte_order_mark_overrides_the_declared_code_page() {
        let decode = |data: &[u8]| try_decode_with_codepage(data, 1252);
        assert_eq!(decode(b"\xc3\xa9").as_deref(), Some("\u{00C3}\u{00A9}"));
        assert_eq!(decode(b"\xef\xbb\xbf\xc3\xa9").as_deref(), Some("\u{00E9}"));
        assert_eq!(decode(b"\xff\xfe\xe9\x00").as_deref(), Some("\u{00E9}"));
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
    fn decodes_iso2022_jp_html_body() {
        // Japanese text in ISO-2022-JP is all 7-bit, so it is also valid UTF-8.
        let encoded: &[u8] = b"<p>\x1b$BF|K\\\x1b(B</p>";
        // A body already re-encoded as UTF-8 stays UTF-8.
        let reencoded = "<p>\u{65E5}\u{672C}</p>".as_bytes();

        for html in [encoded, reencoded] {
            let raw = build_msg(&[
                (
                    "__properties_version1.0",
                    &properties_bytes(&[(PR_INTERNET_CPID, 50220)]),
                ),
                ("__substg1.0_10130102", html),
            ]);
            let res = MarkItFast::new()
                .convert_bytes(&raw, &StreamInfo::with_extension("msg"))
                .unwrap();
            assert_eq!(
                res.markdown,
                "# Email Message\n\n## Content\n\n\u{65E5}\u{672C}"
            );
        }
    }

    #[test]
    fn email_details_adds_cc_bcc_date_and_attachment_names() {
        // 2024-02-29 23:59:58 UTC as a FILETIME.
        let sent: u64 = (1_709_251_198 + 11_644_473_600) * 10_000_000;
        let mut props = properties_bytes(&[]);
        props.extend_from_slice(&((PR_CLIENT_SUBMIT_TIME << 16) | PT_SYSTIME).to_le_bytes());
        props.extend_from_slice(&6u32.to_le_bytes());
        props.extend_from_slice(&sent.to_le_bytes());

        let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        for i in 0..4 {
            comp.create_storage(format!("/__attach_version1.0_#0000000{i}"))
                .unwrap();
        }
        // Attachment property tables have an 8-byte header.
        let hidden = |flag: u64| {
            let mut buf = vec![0u8; ATTACHMENT_PROPERTIES_HEADER_SIZE];
            buf.extend_from_slice(&((PR_ATTACHMENT_HIDDEN << 16) | PT_BOOLEAN).to_le_bytes());
            buf.extend_from_slice(&6u32.to_le_bytes());
            buf.extend_from_slice(&flag.to_le_bytes());
            buf
        };
        for (path, data) in [
            ("/__properties_version1.0", props),
            (
                "/__attach_version1.0_#00000000/__properties_version1.0",
                hidden(0),
            ),
            (
                "/__attach_version1.0_#00000001/__properties_version1.0",
                hidden(1),
            ),
            ("/__substg1.0_0E03001F", utf16le("carol@example.com")),
            ("/__substg1.0_0E02001F", utf16le("dan@example.com")),
            ("/__substg1.0_0037001F", utf16le("Report")),
            ("/__substg1.0_1000001F", utf16le("Body")),
            (
                "/__attach_version1.0_#00000000/__substg1.0_3707001F",
                utf16le("quarterly\r\nreport.pdf"),
            ),
            (
                "/__attach_version1.0_#00000000/__substg1.0_3704001F",
                utf16le("QUARTE~1.PDF"),
            ),
            (
                "/__attach_version1.0_#00000001/__substg1.0_3704001E",
                b"notes.txt\x00".to_vec(),
            ),
            (
                "/__attach_version1.0_#00000002/__substg1.0_3001001F",
                utf16le("Fwd: minutes"),
            ),
            (
                "/__attach_version1.0_#00000003/__substg1.0_3707001F",
                utf16le(&"a".repeat(4000)),
            ),
        ] {
            comp.create_stream(path).unwrap().write_all(&data).unwrap();
        }
        let raw = comp.into_inner().into_inner();
        let info = StreamInfo::with_extension("msg");

        let plain = OutlookMsgConverter
            .convert(&raw, &info, &ConversionOptions::default())
            .unwrap();
        assert_eq!(
            plain.markdown,
            "# Email Message\n\n**Subject:** Report\n\n## Content\n\nBody"
        );

        let options = ConversionOptions::default().with_email_details(true);
        let detailed = OutlookMsgConverter.convert(&raw, &info, &options).unwrap();
        assert_eq!(
            detailed.markdown,
            "# Email Message\n\n**Cc:** carol@example.com\n**Bcc:** dan@example.com\n\
             **Subject:** Report\n\
             **Date:** 2024-02-29 23:59:58 UTC\n\n## Attachments\n\n\
             - quarterly report.pdf\n- notes.txt (hidden)\n- Fwd: minutes\n- (unnamed attachment)\n\n\
             ## Content\n\nBody"
        );
    }

    #[test]
    fn email_details_shows_smtp_address_of_exchange_senders() {
        let dn = "/O=EXAMPLE/OU=EXCHANGE/CN=RECIPIENTS/CN=ALICE";
        let from = utf16le(dn);
        let smtp = utf16le("alice@example.com");
        let info = StreamInfo::with_extension("msg");
        let options = ConversionOptions::default().with_email_details(true);
        let convert = |streams: &[(&str, &[u8])], options: &ConversionOptions| {
            OutlookMsgConverter
                .convert(&build_msg(streams), &info, options)
                .unwrap()
                .markdown
        };
        let both: [(&str, &[u8]); 2] = [
            ("__substg1.0_0C1F001F", &from),
            ("__substg1.0_5D01001F", &smtp),
        ];

        assert!(convert(&both, &options).contains("**From:** alice@example.com\n"));
        // The default output stays what `markitdown` prints.
        assert!(convert(&both, &ConversionOptions::default()).contains(dn));
        // Without an SMTP address the original value is kept.
        assert!(convert(&both[..1], &options).contains(dn));
        // A sender that already is an address is not replaced.
        let other = utf16le("bob@example.com");
        let direct: [(&str, &[u8]); 2] = [
            ("__substg1.0_0C1F001F", &other),
            ("__substg1.0_5D01001F", &smtp),
        ];
        assert!(convert(&direct, &options).contains("**From:** bob@example.com\n"));
    }

    #[test]
    fn email_details_falls_back_when_sender_address_is_missing() {
        let smtp = utf16le("alice@example.com");
        let name = utf16le("Alice Example");
        let info = StreamInfo::with_extension("msg");
        let options = ConversionOptions::default().with_email_details(true);
        let convert = |streams: &[(&str, &[u8])], options: &ConversionOptions| {
            OutlookMsgConverter
                .convert(&build_msg(streams), &info, options)
                .unwrap()
                .markdown
        };
        let both: [(&str, &[u8]); 2] = [
            ("__substg1.0_5D01001F", &smtp),
            ("__substg1.0_0C1A001F", &name),
        ];

        assert!(convert(&both, &options).contains("**From:** alice@example.com\n"));
        assert!(convert(&both[1..], &options).contains("**From:** Alice Example\n"));
        // The default output stays what `markitdown` prints.
        assert!(!convert(&both, &ConversionOptions::default()).contains("**From:**"));
    }

    #[test]
    fn formats_filetimes_and_rejects_unset_or_absurd_ones() {
        assert_eq!(format_filetime(0), None);
        assert_eq!(format_filetime(u64::MAX), None);
        assert_eq!(
            format_filetime(116_444_736_000_000_000).as_deref(),
            Some("1970-01-01 00:00:00 UTC")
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
