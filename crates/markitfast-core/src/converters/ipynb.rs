//! Jupyter Notebook (`.ipynb`) converter.
//!
//! Parses notebook JSON with `serde_json` and renders Markdown, code, and raw
//! cells into Markdown matching Microsoft MarkItDown `v0.1.10`.

use std::borrow::Cow;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};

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

/// Typed notebook root that skips heavy fields such as cell `outputs` in-place
/// without allocating a `serde_json::Value` DOM.
struct ParsedNotebook {
    metadata: NotebookMetadata,
    cells: Option<CellsField>,
    worksheets: Vec<Worksheet>,
}

#[derive(Default)]
struct NotebookMetadata {
    language_info_name: Option<String>,
    kernelspec_language: Option<String>,
    title: Option<String>,
}

enum CellsField {
    Null,
    Array(Vec<NotebookCell>),
    Invalid,
}

#[derive(Default)]
struct Worksheet {
    cells: Vec<NotebookCell>,
}

#[derive(Default)]
struct NotebookCell {
    cell_type: String,
    source: Option<String>,
    input: Option<String>,
    level: Option<u64>,
}

impl NotebookCell {
    fn source_len(&self) -> usize {
        self.source
            .as_ref()
            .or(self.input.as_ref())
            .map_or(0, String::len)
    }

    fn into_source(self) -> String {
        self.source.or(self.input).unwrap_or_default()
    }
}

/// Deserializes a JSON string or returns `None` for any non-string JSON value.
struct LenientString(Option<String>);

impl<'de> Deserialize<'de> for LenientString {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct StrVisitor;
        impl<'de> Visitor<'de> for StrVisitor {
            type Value = LenientString;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json value")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(Some(v.to_owned())))
            }

            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(Some(v)))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(LenientString(None))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientString(None))
            }
        }
        deserializer.deserialize_any(StrVisitor)
    }
}

/// Deserializes a JSON unsigned integer or returns `None` for any non-u64 value.
struct LenientU64(Option<u64>);

impl<'de> Deserialize<'de> for LenientU64 {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct U64Visitor;
        impl<'de> Visitor<'de> for U64Visitor {
            type Value = LenientU64;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json value")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(Some(v)))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(u64::try_from(v).ok()))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(None))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(None))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(None))
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientU64(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(LenientU64(None))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientU64(None))
            }
        }
        deserializer.deserialize_any(U64Visitor)
    }
}

/// Deserializes a cell `source` / `input` field (either a string or array of strings)
/// directly into a single concatenated `String`.
struct CellSource(String);

impl<'de> Deserialize<'de> for CellSource {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct SourceVisitor;
        impl<'de> Visitor<'de> for SourceVisitor {
            type Value = CellSource;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("string or array of strings")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(v.to_owned()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(v))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = String::new();
                while let Some(item) = seq.next_element::<LenientString>()? {
                    if let Some(s) = item.0 {
                        out.push_str(&s);
                    }
                }
                Ok(CellSource(out))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellSource(String::new()))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(CellSource(String::new()))
            }
        }
        deserializer.deserialize_any(SourceVisitor)
    }
}

/// Deserializes a cell object (skipping `outputs` and other unused fields in-place)
/// or returns `None` if the array element is not a JSON object.
struct CellEntry(Option<NotebookCell>);

impl<'de> Deserialize<'de> for CellEntry {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct CellVisitor;
        impl<'de> Visitor<'de> for CellVisitor {
            type Value = CellEntry;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("notebook cell object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut cell = NotebookCell::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "cell_type" => {
                            if let Some(s) = map.next_value::<LenientString>()?.0 {
                                cell.cell_type = s;
                            }
                        }
                        "source" => {
                            cell.source = Some(map.next_value::<CellSource>()?.0);
                        }
                        "input" => {
                            cell.input = Some(map.next_value::<CellSource>()?.0);
                        }
                        "level" => {
                            cell.level = map.next_value::<LenientU64>()?.0;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(CellEntry(Some(cell)))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellEntry(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(CellEntry(None))
            }
        }
        deserializer.deserialize_any(CellVisitor)
    }
}

impl<'de> Deserialize<'de> for CellsField {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct CellsVisitor;
        impl<'de> Visitor<'de> for CellsVisitor {
            type Value = CellsField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("cells array or null")
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Null)
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut cells = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(entry) = seq.next_element::<CellEntry>()? {
                    if let Some(cell) = entry.0 {
                        cells.push(cell);
                    }
                }
                Ok(CellsField::Array(cells))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Invalid)
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Invalid)
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Invalid)
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Invalid)
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(CellsField::Invalid)
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(CellsField::Invalid)
            }
        }
        deserializer.deserialize_any(CellsVisitor)
    }
}

struct LenientSubMapField {
    key_target: &'static str,
    value: Option<String>,
}

fn deserialize_submap_string_field<'de, D: de::Deserializer<'de>>(
    deserializer: D,
    target_key: &'static str,
) -> std::result::Result<Option<String>, D::Error> {
    struct SubMapVisitor(&'static str);
    impl<'de> Visitor<'de> for SubMapVisitor {
        type Value = LenientSubMapField;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any json value")
        }

        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut found = None;
            while let Some(key) = map.next_key::<String>()? {
                if key == self.0 {
                    found = map.next_value::<LenientString>()?.0;
                } else {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(LenientSubMapField {
                key_target: self.0,
                value: found,
            })
        }

        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }

        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(LenientSubMapField {
                key_target: self.0,
                value: None,
            })
        }
    }
    let res = deserializer.deserialize_any(SubMapVisitor(target_key))?;
    let _ = res.key_target;
    Ok(res.value)
}

struct LanguageInfoName(Option<String>);
impl<'de> Deserialize<'de> for LanguageInfoName {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(Self(deserialize_submap_string_field(deserializer, "name")?))
    }
}

struct KernelspecLanguage(Option<String>);
impl<'de> Deserialize<'de> for KernelspecLanguage {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(Self(deserialize_submap_string_field(
            deserializer,
            "language",
        )?))
    }
}

impl<'de> Deserialize<'de> for NotebookMetadata {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct MetaVisitor;
        impl<'de> Visitor<'de> for MetaVisitor {
            type Value = NotebookMetadata;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("notebook metadata")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut meta = NotebookMetadata::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "language_info" => {
                            meta.language_info_name = map.next_value::<LanguageInfoName>()?.0;
                        }
                        "kernelspec" => {
                            meta.kernelspec_language = map.next_value::<KernelspecLanguage>()?.0;
                        }
                        "title" => {
                            meta.title = map.next_value::<LenientString>()?.0;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(meta)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(NotebookMetadata::default())
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(NotebookMetadata::default())
            }
        }
        deserializer.deserialize_any(MetaVisitor)
    }
}

impl<'de> Deserialize<'de> for Worksheet {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct WsVisitor;
        impl<'de> Visitor<'de> for WsVisitor {
            type Value = Worksheet;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("legacy worksheet")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut ws = Worksheet::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "cells" {
                        if let CellsField::Array(cells) = map.next_value::<CellsField>()? {
                            ws.cells = cells;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(ws)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(Worksheet::default())
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Worksheet::default())
            }
        }
        deserializer.deserialize_any(WsVisitor)
    }
}

struct LenientWorksheets(Vec<Worksheet>);

impl<'de> Deserialize<'de> for LenientWorksheets {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct WsListVisitor;
        impl<'de> Visitor<'de> for WsListVisitor {
            type Value = LenientWorksheets;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("worksheets array")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(ws) = seq.next_element::<Worksheet>()? {
                    out.push(ws);
                }
                Ok(LenientWorksheets(out))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientWorksheets(Vec::new()))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientWorksheets(Vec::new()))
            }
        }
        deserializer.deserialize_any(WsListVisitor)
    }
}

impl<'de> Deserialize<'de> for ParsedNotebook {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct NotebookVisitor;
        impl<'de> Visitor<'de> for NotebookVisitor {
            type Value = ParsedNotebook;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a json object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut metadata = NotebookMetadata::default();
                let mut cells = None;
                let mut worksheets = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "metadata" => {
                            metadata = map.next_value::<NotebookMetadata>()?;
                        }
                        "cells" => {
                            cells = Some(map.next_value::<CellsField>()?);
                        }
                        "worksheets" => {
                            worksheets = map.next_value::<LenientWorksheets>()?.0;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedNotebook {
                    metadata,
                    cells,
                    worksheets,
                })
            }
        }
        deserializer.deserialize_map(NotebookVisitor)
    }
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
                let Ok(text) = std::str::from_utf8(bytes) else {
                    return false;
                };
                return is_notebook_json_str(text);
            }
        }

        // Fast path for UTF-8 (with optional BOM) without allocating.
        if charset.is_none()
            && !bytes.starts_with(&[0xFF, 0xFE])
            && !bytes.starts_with(&[0xFE, 0xFF])
        {
            let Ok(text) = std::str::from_utf8(bytes) else {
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

        // Borrow UTF-8 input: saved outputs can make a notebook large, and
        // `decode_text` would copy all of it.
        let charset = normalize_ipynb_charset(info.charset.as_deref());
        let text = match std::str::from_utf8(bytes) {
            Ok(text) if matches!(charset, None | Some("utf-8")) => Cow::Borrowed(text),
            _ => Cow::Owned(decode_text(bytes, charset)?),
        };
        let text = text.trim_start_matches('\u{feff}');
        if text.trim().is_empty() {
            return Ok(DocumentConverterResult::new(""));
        }

        let notebook: ParsedNotebook = serde_json::from_str(text)
            .map_err(|e| Error::Conversion(format!("invalid ipynb json: {e}")))?;

        let language = extract_notebook_language(&notebook.metadata);
        let cells = extract_notebook_cells(notebook.cells, notebook.worksheets)?;

        // Size the output from the cell sources, not the input: outputs are
        // skipped, and the caller keeps whatever is reserved here.
        let capacity = cells.iter().map(|cell| cell.source_len() + 16).sum();
        let mut out = String::with_capacity(capacity);
        let mut wrote_any = false;
        let mut title: Option<String> = None;

        for cell in cells {
            let cell_type = cell.cell_type.clone();
            let level = cell.level;
            let source = cell.into_source();

            match cell_type.as_str() {
                "markdown" => {
                    if title.is_none() {
                        title = first_h1_title(&source);
                    }
                    if wrote_any {
                        out.push_str("\n\n");
                    }
                    out.push_str(&source);
                    wrote_any = true;
                }
                "heading" => {
                    let level = level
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
                        if wrote_any {
                            out.push_str("\n\n");
                        }
                        out.push_str(&rendered);
                        wrote_any = true;
                    }
                }
                "code" => {
                    if wrote_any {
                        out.push_str("\n\n");
                    }
                    push_ipynb_fence(&mut out, &source, Some(&language));
                    wrote_any = true;
                }
                "raw" => {
                    if wrote_any {
                        out.push_str("\n\n");
                    }
                    push_ipynb_fence(&mut out, &source, None);
                    wrote_any = true;
                }
                _ => {}
            }
        }

        if let Some(meta_title) = notebook
            .metadata
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            title = Some(meta_title.to_string());
        }

        Ok(DocumentConverterResult::with_title(out, title))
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

/// Append a notebook code or raw cell fence matching MarkItDown's exact newline
/// convention (` ```{lang}\n{source}\n``` `) while expanding the fence length
/// if `source` itself contains backtick runs of length >= 3.
fn push_ipynb_fence(out: &mut String, source: &str, language: Option<&str>) {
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
    let fence_len = (max_run + 1).max(3);
    let lang = language.unwrap_or("");
    out.reserve(fence_len * 2 + lang.len() + source.len() + 2);
    for _ in 0..fence_len {
        out.push('`');
    }
    out.push_str(lang);
    out.push('\n');
    out.push_str(source);
    out.push('\n');
    for _ in 0..fence_len {
        out.push('`');
    }
}

fn is_notebook_json_str(text: &str) -> bool {
    let text = text.trim_start_matches('\u{feff}');
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    if !trimmed.contains("\"nbformat\"") || !trimmed.contains("\"nbformat_minor\"") {
        return false;
    }
    serde_json::from_str::<NotebookProbe>(trimmed).is_ok()
}

fn extract_notebook_language(meta: &NotebookMetadata) -> String {
    let raw = meta
        .language_info_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            meta.kernelspec_language
                .as_deref()
                .filter(|s| !s.trim().is_empty())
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

fn extract_notebook_cells(
    cells: Option<CellsField>,
    worksheets: Vec<Worksheet>,
) -> Result<Vec<NotebookCell>> {
    if let Some(cells_field) = cells {
        return match cells_field {
            CellsField::Null => Ok(Vec::new()),
            CellsField::Array(arr) => Ok(arr),
            CellsField::Invalid => Err(Error::Conversion(
                "ipynb 'cells' field must be an array".into(),
            )),
        };
    }

    // Legacy nbformat v3 notebooks store cells inside `worksheets[*].cells`.
    let mut collected = Vec::new();
    for ws in worksheets {
        collected.extend(ws.cells);
    }
    Ok(collected)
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
    fn output_buffer_is_not_sized_by_skipped_cell_outputs() {
        let image = "A".repeat(1_000_000);
        let raw = format!(
            r#"{{"nbformat":4,"nbformat_minor":5,"cells":[{{"cell_type":"code","source":"x = 1","outputs":[{{"data":{{"image/png":"{image}"}}}}]}}]}}"#
        );
        let res = IpynbConverter
            .convert(
                raw.as_bytes(),
                &StreamInfo::with_extension("ipynb"),
                &ConversionOptions::default(),
            )
            .unwrap();
        assert_eq!(res.markdown, "```python\nx = 1\n```");
        let capacity = res.markdown.capacity();
        assert!(capacity < 1_000, "capacity {capacity}");
    }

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
