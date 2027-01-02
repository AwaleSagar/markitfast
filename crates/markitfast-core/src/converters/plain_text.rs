//! Plain-text pass-through converter matching MarkItDown's `PlainTextConverter`.

use super::decode_text;
use crate::{
    ConversionOptions, Converter, DocumentConverterResult, PRIORITY_GENERIC_FILE_FORMAT, Result,
    StreamInfo,
};

/// Text-based extensions handled by [`PlainTextConverter`] as a generic fallback.
const TEXT_EXTENSIONS: &[&str] = &[".txt", ".text", ".md", ".markdown", ".json", ".jsonl"];

/// Plain text converter, matching MarkItDown's `PlainTextConverter`.
///
/// Decodes UTF-8, UTF-16 (with BOM), and explicit `charset` hints via [`decode_text`].
/// Always runs at [`PRIORITY_GENERIC_FILE_FORMAT`] so format-specific converters take
/// precedence.
pub struct PlainTextConverter;

impl Converter for PlainTextConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        if info.charset.is_some() {
            return true;
        }
        if info
            .extension
            .as_deref()
            .is_some_and(|ext| TEXT_EXTENSIONS.contains(&ext))
        {
            return true;
        }
        info.mimetype_essence().is_some_and(|mime| {
            mime.starts_with("text/")
                || mime == "application/json"
                || mime == "application/markdown"
        })
    }

    fn priority(&self) -> f64 {
        PRIORITY_GENERIC_FILE_FORMAT
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        _options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        let text = decode_text(bytes, info.charset.as_deref())?;
        Ok(DocumentConverterResult::new(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_text_extensions_mimetypes_and_charsets() {
        assert!(PlainTextConverter.accepts(&StreamInfo::with_extension("txt")));
        assert!(PlainTextConverter.accepts(&StreamInfo::with_extension("md")));
        assert!(PlainTextConverter.accepts(&StreamInfo::with_mimetype("text/plain")));
        assert!(PlainTextConverter.accepts(&StreamInfo::with_mimetype("application/markdown")));
        assert!(PlainTextConverter.accepts(&StreamInfo {
            charset: Some("utf-8".into()),
            ..Default::default()
        }));
        assert!(!PlainTextConverter.accepts(&StreamInfo::with_extension("pdf")));
        assert!(
            !PlainTextConverter.accepts(&StreamInfo::with_mimetype("application/octet-stream"))
        );
    }

    #[test]
    fn decodes_utf16_and_bom_and_empty() {
        let opts = ConversionOptions::default();
        let empty = PlainTextConverter
            .convert(b"", &StreamInfo::with_extension("txt"), &opts)
            .unwrap();
        assert_eq!(empty.markdown, "");

        let utf16 = b"\xFF\xFEH\x00i\x00";
        let res = PlainTextConverter
            .convert(utf16, &StreamInfo::with_extension("txt"), &opts)
            .unwrap();
        assert_eq!(res.markdown, "Hi");
    }

    #[test]
    fn decodes_python_codec_name_hints() {
        // The CLI and the Python package pass `codecs.lookup(name).name` through.
        let cases: [(&str, &[u8], &str); 8] = [
            ("utf-16-le", b"H\x00i\x00", "Hi"),
            ("utf-16-be", b"\x00H\x00i", "Hi"),
            ("utf_8", b"caf\xC3\xA9", "caf\u{e9}"),
            ("utf-8-sig", b"\xEF\xBB\xBFHi", "Hi"),
            ("latin-1", b"caf\xE9", "caf\u{e9}"),
            ("euc_kr", b"\xC7\xD1", "\u{d55c}"),
            ("iso2022_jp", b"\x1b$B$\"\x1b(B", "\u{3042}"),
            ("mac-roman", b"caf\x8E", "caf\u{e9}"),
        ];
        for (charset, bytes, expected) in cases {
            let info = StreamInfo {
                charset: Some(charset.into()),
                ..StreamInfo::with_extension("txt")
            };
            let res = PlainTextConverter
                .convert(bytes, &info, &ConversionOptions::default())
                .unwrap();
            assert_eq!(res.markdown, expected, "{charset}");
        }
    }

    #[test]
    fn rejects_unknown_charset_hint() {
        let opts = ConversionOptions::default();
        let info = StreamInfo {
            extension: Some(".txt".into()),
            charset: Some("invalid-charset-xyz".into()),
            ..Default::default()
        };
        assert!(PlainTextConverter.convert(b"hello", &info, &opts).is_err());
    }
}
