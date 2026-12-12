//! JSON and JSON Lines converter matching MarkItDown's verbatim text output.

use serde::de::IgnoredAny;

use super::decode_text;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// JSON and JSONL converter.
///
/// Validates that the input is syntactically valid JSON (or JSON Lines for `.jsonl` /
/// NDJSON inputs) and returns the decoded UTF-8 text verbatim so output stays 100%
/// compatible with Microsoft MarkItDown `v0.1.10`.
pub struct JsonConverter;

impl JsonConverter {
    fn is_jsonl(info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".jsonl")
            || info
                .mimetype_essence()
                .is_some_and(|mime| mime == "application/jsonl" || mime == "application/x-ndjson")
    }
}

impl Converter for JsonConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        // Never intercept Jupyter notebooks, which are handled by IpynbConverter.
        if info.extension.as_deref() == Some(".ipynb")
            || info.mimetype_essence() == Some("application/x-ipynb+json")
        {
            return false;
        }
        matches!(info.extension.as_deref(), Some(".json" | ".jsonl"))
            || info.mimetype_essence().is_some_and(|mime| {
                matches!(
                    mime,
                    "application/json" | "text/json" | "application/jsonl" | "application/x-ndjson"
                )
            })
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

        if Self::is_jsonl(info) {
            for (idx, raw_line) in text.lines().enumerate() {
                let line = raw_line.trim();
                if line.is_empty() {
                    continue;
                }
                serde_json::from_str::<IgnoredAny>(line).map_err(|err| {
                    Error::Conversion(format!("invalid JSONL on line {}: {err}", idx + 1))
                })?;
            }
        } else {
            serde_json::from_str::<IgnoredAny>(&text)
                .map_err(|err| Error::Conversion(format!("invalid JSON: {err}")))?;
        }

        Ok(DocumentConverterResult::new(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_json_and_jsonl_but_not_ipynb() {
        assert!(JsonConverter.accepts(&StreamInfo::with_extension("json")));
        assert!(JsonConverter.accepts(&StreamInfo::with_extension("jsonl")));
        assert!(JsonConverter.accepts(&StreamInfo::with_mimetype("application/json")));
        assert!(!JsonConverter.accepts(&StreamInfo::with_extension("ipynb")));
        assert!(!JsonConverter.accepts(&StreamInfo::with_mimetype("application/x-ipynb+json")));
        assert!(!JsonConverter.accepts(&StreamInfo::with_extension("txt")));
    }

    #[test]
    fn preserves_valid_json_and_jsonl_verbatim() {
        let opts = ConversionOptions::default();
        let json = "{\n  \"key\": \"caf\u{00E9}\"\n}\n";
        let res = JsonConverter
            .convert(json.as_bytes(), &StreamInfo::with_extension("json"), &opts)
            .unwrap();
        assert_eq!(res.markdown, json);
        assert_eq!(res.title, None);

        let jsonl = "{\"a\": 1}\n{\"b\": 2}\n";
        let res = JsonConverter
            .convert(
                jsonl.as_bytes(),
                &StreamInfo::with_extension("jsonl"),
                &opts,
            )
            .unwrap();
        assert_eq!(res.markdown, jsonl);
    }

    #[test]
    fn handles_empty_and_rejects_malformed_json() {
        let opts = ConversionOptions::default();
        let empty = JsonConverter
            .convert(b"", &StreamInfo::with_extension("json"), &opts)
            .unwrap();
        assert_eq!(empty.markdown, "");

        let err = JsonConverter
            .convert(
                b"{\"broken\": [1, 2, ",
                &StreamInfo::with_extension("json"),
                &opts,
            )
            .unwrap_err();
        assert!(matches!(err, Error::Conversion(_)));

        let err_jsonl = JsonConverter
            .convert(
                b"{\"ok\": true}\n{bad}\n",
                &StreamInfo::with_extension("jsonl"),
                &opts,
            )
            .unwrap_err();
        assert!(matches!(err_jsonl, Error::Conversion(_)));
    }
}
