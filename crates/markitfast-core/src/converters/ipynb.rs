//! Jupyter Notebook (`.ipynb`) converter.
//!
//! Parses notebook JSON with `serde_json` and renders Markdown, code, and raw
//! cells into Markdown matching Microsoft MarkItDown `v0.1.10`.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::decode_text;
use crate::markdown::heading;
use crate::{ConversionOptions, Converter, DocumentConverterResult, Error, Result, StreamInfo};

/// Lightweight probe used by [`IpynbConverter::accepts_bytes`] to verify that
/// a JSON payload is a Jupyter notebook object without building a full DOM.
#[derive(Deserialize)]
struct NotebookProbe {
    #[serde(rename = "nbformat")]
    _nbformat: IgnoredAny,
    #[serde(rename = "nbformat_minor")]
    _nbformat_minor: IgnoredAny,
}

/// Converts Jupyter Notebook (`.ipynb`) files to Markdown, matching MarkItDown's
/// `IpynbConverter`.
pub struct IpynbConverter;

impl IpynbConverter {
    fn looks_like_notebook_json(bytes: &[u8], info: &StreamInfo) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let charset = info.charset.as_deref().map(str::trim);
        if let Some(cs) = charset {
            if is_ascii_label(cs) {
                if !bytes.is_ascii() {
                    return false;
                }
                let Ok(text) = std::str::from_utf8(bytes) else {
                    return false;
                };
                return is_notebook_json_str(text);
            }
            if is_utf8_label(cs) {
                let utf8_body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                let Ok(text) = std::str::from_utf8(utf8_body) else {
                    return false;
                };
                return is_notebook_json_str(text);
            }
        }

        // Fast path for UTF-8 (with optional BOM) without allocating.
        let utf8_body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        if charset.is_none()
            && !bytes.starts_with(&[0xFF, 0xFE])
            && !bytes.starts_with(&[0xFE, 0xFF])
        {
            let Ok(text) = std::str::from_utf8(utf8_body) else {
                return false;
            };
            return is_notebook_json_str(text);
        }

        let Ok(text) = decode_text(bytes, normalize_ipynb_charset(charset)) else {
            return false;
        };
        is_notebook_json_str(&text)
    }
}

impl Converter for IpynbConverter {
    fn accepts(&self, info: &StreamInfo) -> bool {
        info.extension.as_deref() == Some(".ipynb")
            || info.mimetype_essence() == Some("application/x-ipynb+json")
    }

    fn accepts_bytes(&self, bytes: &[u8], info: &StreamInfo) -> bool {
        if self.accepts(info) {
            return true;
        }
        let is_json_candidate = info.extension.as_deref() == Some(".json")
            || info
                .mimetype_essence()
                .is_some_and(|m| m == "application/json" || m == "text/json");
        if is_json_candidate {
            return Self::looks_like_notebook_json(bytes, info);
        }
        false
    }

    fn convert(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
        options: &ConversionOptions,
    ) -> Result<DocumentConverterResult> {
        if bytes.len() > options.max_input_bytes {
            return Err(Error::InputTooLarge {
                limit: options.max_input_bytes,
            });
        }

        let text = decode_text(bytes, normalize_ipynb_charset(info.charset.as_deref()))?;
        if text.trim().is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let root: Value = serde_json::from_str(&text)
            .map_err(|e| Error::Conversion(format!("invalid ipynb json: {e}")))?;

        let Some(obj) = root.as_object() else {
            return Err(Error::Conversion("ipynb root must be a json object".into()));
        };

        let language = extract_notebook_language(obj);
        let cells = extract_notebook_cells(obj)?;

        let mut parts: Vec<String> = Vec::with_capacity(cells.len());
        let mut title: Option<String> = None;

        for cell in cells {
            let Some(cell_obj) = cell.as_object() else {
                continue;
            };
            let cell_type = cell_obj
                .get("cell_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            let source = extract_cell_source(cell_obj);

            match cell_type {
                "markdown" => {
                    if title.is_none() {
                        title = first_h1_title(&source);
                    }
                    parts.push(source);
                }
                "heading" => {
                    let level = cell_obj
                        .get("level")
                        .and_then(Value::as_u64)
                        .and_then(|n| u8::try_from(n).ok())
                        .unwrap_or(1)
                        .clamp(1, 6);
                    if level == 1 && title.is_none() {
                        let trimmed = source.trim();
                        if !trimmed.is_empty() {
                            title = Some(trimmed.to_string());
                        }
                    }
                    let rendered = heading(level, &source);
                    if !rendered.is_empty() {
                        parts.push(rendered);
                    }
                }
                "code" => {
                    parts.push(format_ipynb_fence(&source, Some(&language)));
                }
                "raw" => {
                    parts.push(format_ipynb_fence(&source, None));
                }
                _ => {}
            }
        }

        if let Some(meta_title) = obj
            .get("metadata")
            .and_then(Value::as_object)
            .and_then(|meta| meta.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            title = Some(meta_title.to_string());
        }

        Ok(DocumentConverterResult::with_title(
            parts.join("\n\n"),
            title,
        ))
    }
}

fn normalize_ipynb_charset(hint: Option<&str>) -> Option<&str> {
    let trimmed = hint.map(str::trim).filter(|s| !s.is_empty())?;
    if is_utf8_label(trimmed) {
        Some("utf-8")
    } else {
        Some(trimmed)
    }
}

fn is_utf8_label(label: &str) -> bool {
    label.eq_ignore_ascii_case("utf-8")
        || label.eq_ignore_ascii_case("utf8")
        || label.eq_ignore_ascii_case("utf_8")
        || label.eq_ignore_ascii_case("utf-8-sig")
        || label.eq_ignore_ascii_case("utf_8_sig")
        || label.eq_ignore_ascii_case("utf8-sig")
}

fn is_ascii_label(label: &str) -> bool {
    label.eq_ignore_ascii_case("ascii") || label.eq_ignore_ascii_case("us-ascii")
}

/// Format a notebook code or raw cell fence matching MarkItDown's exact newline
/// convention (` ```{lang}\n{source}\n``` `) while expanding the fence length
/// if `source` itself contains backtick runs of length >= 3.
fn format_ipynb_fence(source: &str, language: Option<&str>) -> String {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for b in source.bytes() {
        if b == b'`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    let fence = "`".repeat((max_run + 1).max(3));
    let lang = language.unwrap_or("");
    format!("{fence}{lang}\n{source}\n{fence}")
}

fn is_notebook_json_str(text: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    if !trimmed.contains("\"nbformat\"") || !trimmed.contains("\"nbformat_minor\"") {
        return false;
    }
    serde_json::from_str::<NotebookProbe>(trimmed).is_ok()
}

fn extract_notebook_language(root: &serde_json::Map<String, Value>) -> String {
    let raw = root
        .get("metadata")
        .and_then(Value::as_object)
        .and_then(|meta| {
            meta.get("language_info")
                .and_then(Value::as_object)
                .and_then(|li| li.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    meta.get("kernelspec")
                        .and_then(Value::as_object)
                        .and_then(|ks| ks.get("language"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                })
        });

    let Some(lang) = raw else {
        return "python".to_string();
    };

    let sanitized: String = lang
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '`' && !ch.is_whitespace())
        .collect();
    if sanitized.is_empty() {
        "python".to_string()
    } else {
        sanitized.to_ascii_lowercase()
    }
}

fn extract_notebook_cells(root: &serde_json::Map<String, Value>) -> Result<Vec<&Value>> {
    if let Some(cells_val) = root.get("cells") {
        if cells_val.is_null() {
            return Ok(Vec::new());
        }
        let Some(arr) = cells_val.as_array() else {
            return Err(Error::Conversion(
                "ipynb 'cells' field must be an array".into(),
            ));
        };
        return Ok(arr.iter().collect());
    }

    // Legacy nbformat v3 notebooks store cells inside `worksheets[*].cells`.
    if let Some(worksheets) = root.get("worksheets").and_then(Value::as_array) {
        let mut collected = Vec::new();
        for ws in worksheets {
            if let Some(arr) = ws.get("cells").and_then(Value::as_array) {
                collected.extend(arr.iter());
            }
        }
        return Ok(collected);
    }

    Ok(Vec::new())
}

fn extract_cell_source(cell: &serde_json::Map<String, Value>) -> String {
    let source_val = cell.get("source").or_else(|| cell.get("input"));
    match source_val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(lines)) => {
            let mut out = String::new();
            for item in lines {
                if let Some(s) = item.as_str() {
                    out.push_str(s);
                }
            }
            out
        }
        _ => String::new(),
    }
}

fn first_h1_title(markdown: &str) -> Option<String> {
    for line in markdown.lines() {
        if let Some(rest) = line.strip_prefix("# ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_markdown_code_and_raw_cells_with_metadata_language() {
        let raw = r##"{
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": {
                "language_info": { "name": "rust" }
            },
            "cells": [
                {
                    "cell_type": "markdown",
                    "source": ["# Rust Notebook\n", "\n", "Intro text."]
                },
                {
                    "cell_type": "code",
                    "source": ["fn main() {\n", "    println!(\"hi\");\n", "}"]
                },
                {
                    "cell_type": "raw",
                    "source": "raw block"
                }
            ]
        }"##;
        let res = IpynbConverter
            .convert(
                raw.as_bytes(),
                &StreamInfo::with_extension("ipynb"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Rust Notebook"));
        assert_eq!(
            res.markdown,
            "# Rust Notebook\n\nIntro text.\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n```\nraw block\n```"
        );
    }

    #[test]
    fn metadata_title_overrides_h1_and_strips_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            br##"{
                "nbformat": 4,
                "nbformat_minor": 5,
                "metadata": { "title": "Explicit Title" },
                "cells": [
                    { "cell_type": "markdown", "source": ["# Heading Title"] }
                ]
            }"##,
        );
        let res = IpynbConverter
            .convert(
                &bytes,
                &StreamInfo::with_mimetype("application/json"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.title.as_deref(), Some("Explicit Title"));
        assert_eq!(res.markdown, "# Heading Title");
    }

    #[test]
    fn accepts_bytes_distinguishes_notebook_json_from_plain_json() {
        let nb = br#"{"nbformat": 4, "nbformat_minor": 5, "cells": []}"#;
        let plain = br#"{"hello": "world"}"#;
        let json_info = StreamInfo::with_mimetype("application/json");
        assert!(IpynbConverter.accepts_bytes(nb, &json_info));
        assert!(!IpynbConverter.accepts_bytes(plain, &json_info));
    }

    #[test]
    fn handles_empty_and_malformed_notebooks() {
        let empty = IpynbConverter
            .convert(
                b"",
                &StreamInfo::with_extension("ipynb"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(empty.markdown, "");
        assert_eq!(empty.title, None);

        let err = IpynbConverter
            .convert(
                br#"{"nbformat": 4, "cells": [broken"#,
                &StreamInfo::with_extension("ipynb"),
                &ConversionOptions::default(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::Conversion(_)));
    }
}
