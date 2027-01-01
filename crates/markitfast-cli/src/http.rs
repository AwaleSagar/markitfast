//! Optional HTTP input for the native CLI.
use std::borrow::Cow;
use std::path::Path;
use std::time::Duration;

use markitfast_core::{DocumentConverterResult, Error, MarkItFast, StreamInfo};
use ureq::ResponseExt;

use crate::RunError;

pub(super) fn convert(
    md: &MarkItFast,
    source: &str,
    overlay: &StreamInfo,
) -> Result<DocumentConverterResult, RunError> {
    // The CLI owns this process. Respect a provider already installed by rustls.
    #[expect(
        deprecated,
        reason = "ring is the only rustls provider enabled by the workspace"
    )]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .max_redirects(5)
        .build()
        .new_agent();
    let mut response = agent.get(source).call().map_err(|err| {
        // URLs can contain credentials and signed query strings.
        RunError::Failed(match err {
            ureq::Error::StatusCode(code) => format!("HTTP request failed with status {code}"),
            _ => "HTTP request failed".to_owned(),
        })
    })?;
    let limit = md.options().max_input_bytes;
    let headers = response.headers();
    if headers
        .get("content-length")
        .and_then(|h| h.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|length| length > u64::try_from(limit).unwrap_or(u64::MAX))
    {
        return Err(Error::InputTooLarge { limit }.into());
    }

    let url = response.get_uri();
    let mut info = StreamInfo {
        url: Some(url.to_string()),
        ..StreamInfo::default()
    };
    if let Some(value) = headers.get("content-type").and_then(|h| h.to_str().ok()) {
        info.mimetype = value
            .split(';')
            .next()
            .map(|s| s.trim().to_ascii_lowercase());
        info.charset = parameter(value, "charset").map(str::to_owned);
    }
    let filename = headers
        .get("content-disposition")
        .and_then(|h| disposition_filename(h.to_str().ok()?))
        .or_else(|| {
            url.path()
                .rsplit('/')
                .next()
                .filter(|name| name.contains('.'))
                .map(Cow::Borrowed)
        });
    if let Some(name) = filename {
        let hint = StreamInfo::from_path(Path::new(name.as_ref()));
        info.filename = hint.filename;
        info.extension = hint.extension;
    }
    let reader = response.body_mut().as_reader();
    Ok(md.convert_reader(reader, &info.copy_and_update(overlay))?)
}

/// The file name in a `Content-Disposition` header. As in `markitdown`, the
/// extended `filename*` form (RFC 5987) wins over a plain `filename`.
fn disposition_filename(value: &str) -> Option<Cow<'_, str>> {
    parameter(value, "filename*")
        .and_then(decode_extended)
        .or_else(|| parameter(value, "filename").map(Cow::Borrowed))
}

/// Decode `charset'language'percent-encoded-value`; unknown charsets read as UTF-8.
fn decode_extended(value: &str) -> Option<Cow<'_, str>> {
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    let encoded = parts.nth(1)?;
    let encoding =
        encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
    let name = encoding.decode_without_bom_handling(&bytes).0.into_owned();
    (!name.is_empty()).then_some(Cow::Owned(name))
}

fn parameter<'a>(value: &'a str, key: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|part| {
        let (name, raw) = part.split_once('=')?;
        let value = raw.trim().trim_matches('"');
        (name.trim().eq_ignore_ascii_case(key) && !value.is_empty()).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_filename_prefers_the_extended_form() {
        for (header, expected) in [
            ("attachment; filename=a.txt", Some("a.txt")),
            (
                "attachment; filename*=UTF-8''d%C3%A1t%C3%A1%2Ecsv",
                Some("dátá.csv"),
            ),
            (
                "attachment; filename=fallback.txt; Filename*=utf-8'en'data.csv",
                Some("data.csv"),
            ),
            (
                "attachment; filename*=ISO-8859-1''caf%E9.csv",
                Some("café.csv"),
            ),
            (
                "attachment; filename=a.txt; filename*=broken",
                Some("a.txt"),
            ),
            ("attachment", None),
        ] {
            assert_eq!(
                disposition_filename(header).as_deref(),
                expected,
                "{header}"
            );
        }
    }
}
