//! Recursive ZIP archive converter.
//!
//! Reads entries through [`crate::archive::open_zip_archive`] and dispatches
//! each contained file through [`ConversionContext::convert_nested`] so
//! cumulative unpacked bytes, entry counts, compression ratio, codec checks,
//! nesting depth, and timeouts are enforced across nested archives and
//! archive-based document formats (DOCX, PPTX, XLSX, EPUB).

use std::path::Path;

use crate::archive::{open_zip_ordered, sanitize_archive_path};
use crate::{
    ConversionContext, ConversionOptions, Converter, DocumentConverterResult, Error, MarkItFast,
    PRIORITY_GENERIC_FILE_FORMAT, ResourceTracker, Result, StreamInfo,
};

/// Converts generic `.zip` archives to Markdown by recursively converting each
/// contained file, matching Microsoft MarkItDown's `ZipConverter`.
pub struct ZipConverter;

impl Converter for ZipConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".zip")
            || info.mimetype_essence().is_some_and(|m| {
                m == "application/zip"
                    || m == "application/x-zip-compressed"
                    || m.starts_with("application/zip")
            })
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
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
        info: &StreamInfo,
        ctx: &ConversionContext<'_>,
    ) -> Result<DocumentConverterResult> {
        let (mut archive, child_ctx) = open_zip_ordered(bytes, ctx)?;

        let file_path = info
            .url
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| info.local_path.as_deref().filter(|s| !s.is_empty()))
            .or_else(|| info.filename.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or("(unknown)");

        let mut out = format!("Content from the zip file `{file_path}`:\n\n");
        let mut warnings = Vec::new();

        for idx in 0..archive.len() {
            child_ctx.check_timeout()?;

            let entry = match archive.read_entry_by_index(idx, &child_ctx) {
                Ok(entry) => entry,
                // Generic ZIP skips individual members using unsupported codecs
                // (matching MarkItDown), whereas nested document archives
                // (e.g. EPUB/DOCX) propagate UnsupportedArchiveCodec terminally.
                Err(Error::UnsupportedArchiveCodec { .. }) => continue,
                Err(err) if err.is_terminal() => return Err(err),
                Err(_) => continue,
            };

            if entry.is_dir || entry.bytes.is_empty() {
                continue;
            }

            let Some(sanitized_path) = sanitize_archive_path(&entry.name) else {
                continue;
            };

            let member_path = Path::new(&sanitized_path);
            let filename = member_path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned());
            let extension = member_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
            // Intentionally drop outer archive url/local_path/extension so members
            // resolve via their own metadata and content.
            let child_info = StreamInfo {
                extension,
                filename,
                ..Default::default()
            };

            match child_ctx.convert_nested(&entry.bytes, &child_info) {
                Ok(res) => {
                    // Keep opt-in warnings from members, naming the member they came from.
                    warnings.extend(res.warnings.into_iter().map(|mut warning| {
                        warning.message = format!("{sanitized_path}: {}", warning.message);
                        warning
                    }));
                    let body = res.markdown.trim_end();
                    if !body.trim().is_empty() {
                        out.push_str("## File: ");
                        out.push_str(&sanitized_path);
                        out.push_str("\n\n");
                        out.push_str(body);
                        out.push_str("\n\n");
                    }
                }
                Err(err) if err.is_terminal() => return Err(err),
                Err(_) => continue,
            }
        }

        Ok(DocumentConverterResult::new(out.trim_end()).with_warnings(warnings))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in entries {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn converts_nested_zip_and_skips_traversal_and_empty_entries() {
        let inner = make_zip(&[("inner.txt", b"Nested text")]);
        let outer = make_zip(&[
            ("docs/hello.txt", b"Hello world"),
            ("../escape.txt", b"should not appear"),
            ("empty.txt", b""),
            ("sub/nested.zip", &inner),
        ]);

        let mut md = MarkItFast::new();
        md.register(Box::new(ZipConverter));

        let info = StreamInfo {
            extension: Some(".zip".into()),
            filename: Some("bundle.zip".into()),
            ..Default::default()
        };
        let res = md.convert_bytes(&outer, &info).unwrap();
        assert_eq!(
            res.markdown,
            "Content from the zip file `bundle.zip`:\n\n\
             ## File: docs/hello.txt\n\nHello world\n\n\
             ## File: sub/nested.zip\n\n\
             Content from the zip file `nested.zip`:\n\n\
             ## File: inner.txt\n\nNested text"
        );
    }

    #[test]
    fn unknown_header_when_no_name_metadata() {
        let data = make_zip(&[("a.txt", b"hi")]);
        let mut md = MarkItFast::new();
        md.register(Box::new(ZipConverter));
        let res = md.convert_bytes(&data, &StreamInfo::default()).unwrap();
        assert!(
            res.markdown
                .starts_with("Content from the zip file `(unknown)`:\n\n")
        );
    }

    fn make_raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in entries {
            let local_offset = u32::try_from(out.len()).unwrap();
            let name_bytes = name.as_bytes();
            let name_len = u16::try_from(name_bytes.len()).unwrap();
            let data_len = u32::try_from(data.len()).unwrap();
            // Local file header
            out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32 (unused by stored raw reader)
            out.extend_from_slice(&data_len.to_le_bytes()); // compressed size
            out.extend_from_slice(&data_len.to_le_bytes()); // uncompressed size
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);
            // Central directory header
            cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0u16.to_le_bytes()); // flags
            cd.extend_from_slice(&0u16.to_le_bytes()); // method: stored
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
            cd.extend_from_slice(&0u32.to_le_bytes()); // crc32
            cd.extend_from_slice(&data_len.to_le_bytes());
            cd.extend_from_slice(&data_len.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = u32::try_from(out.len()).unwrap();
        let cd_size = u32::try_from(cd.len()).unwrap();
        let count = u16::try_from(entries.len()).unwrap();
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn duplicate_filenames_preserve_each_entry_in_order() {
        let data = make_raw_stored_zip(&[
            ("notes.txt", b"First archived entry."),
            ("notes.txt", b"Second archived entry."),
        ]);
        let md = MarkItFast::new();
        let info = StreamInfo {
            extension: Some(".zip".into()),
            filename: Some("duplicate.zip".into()),
            ..Default::default()
        };
        let res = md.convert_bytes(&data, &info).unwrap();
        assert_eq!(
            res.markdown,
            "Content from the zip file `duplicate.zip`:\n\n\
             ## File: notes.txt\n\nFirst archived entry.\n\n\
             ## File: notes.txt\n\nSecond archived entry."
        );
    }

    #[test]
    fn priority_is_generic() {
        assert_eq!(ZipConverter.priority(), PRIORITY_GENERIC_FILE_FORMAT);
    }
}
