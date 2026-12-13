//! Optional HTTP input for the native CLI.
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
        .and_then(|h| parameter(h.to_str().ok()?, "filename"))
        .or_else(|| {
            url.path()
                .rsplit('/')
                .next()
                .filter(|name| name.contains('.'))
        });
    if let Some(name) = filename {
        let hint = StreamInfo::from_path(Path::new(name));
        info.filename = hint.filename;
        info.extension = hint.extension;
    }
    let reader = response.body_mut().as_reader();
    Ok(md.convert_reader(reader, &info.copy_and_update(overlay))?)
}

fn parameter<'a>(value: &'a str, key: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|part| {
        let (name, raw) = part.split_once('=')?;
        let value = raw.trim().trim_matches('"');
        (name.trim().eq_ignore_ascii_case(key) && !value.is_empty()).then_some(value)
    })
}
