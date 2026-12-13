//! Deadline-based polling shared by the Azure analysis services.

use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::http::{HeaderMap, Response};

use super::{MAX_SERVICE_HTTP_BYTES, azure_poll_url};
use crate::{Error, Result};

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Accept the integer delay-seconds form of Retry-After.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    value.trim().parse().ok().map(Duration::from_secs)
}

#[derive(Clone, Copy)]
pub(super) enum Service {
    DocumentIntelligence,
    ContentUnderstanding,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::DocumentIntelligence => "document intelligence",
            Self::ContentUnderstanding => "content understanding",
        }
    }

    pub(super) fn request_error(self, err: ureq::Error, limit: Duration) -> Error {
        match err {
            ureq::Error::Timeout(_) => Error::Timeout { limit },
            ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                Error::Timeout { limit }
            }
            _ => Error::Conversion(format!("{} request failed: {err}", self.name())),
        }
    }

    pub(super) fn read_body(
        self,
        response: Response<ureq::Body>,
        limit: Duration,
    ) -> Result<Vec<u8>> {
        // Redirects are disabled, so ureq returns the 3xx response to us.
        if response.status().is_redirection() {
            return Err(Error::Conversion(format!(
                "{} redirects are disabled",
                self.name()
            )));
        }
        crate::limits::read_bounded(response.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)
            .map_err(|e| match e {
                Error::Io(io) => self.request_error(io.into(), limit),
                other => other,
            })
    }

    /// Validate the operation URL before constructing any authenticated request.
    pub(super) fn poll_operation(
        self,
        endpoint: &str,
        headers: &HeaderMap,
        started: Instant,
        limit: Duration,
        request: impl Fn(&str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    ) -> Result<Value> {
        let location = headers
            .get("operation-location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                Error::Conversion(format!(
                    "{} 202 response missing Operation-Location header",
                    self.name()
                ))
            })?;
        let url = azure_poll_url(endpoint, location)?;
        self.poll(
            limit,
            headers,
            || started.elapsed(),
            std::thread::sleep,
            |remaining| {
                request(&url)
                    .config()
                    .timeout_global(Some(remaining))
                    .build()
                    .call()
            },
        )
    }

    /// Measure elapsed time from the initial POST, including all waits and GETs.
    fn poll(
        self,
        limit: Duration,
        headers: &HeaderMap,
        elapsed: impl Fn() -> Duration,
        mut sleep: impl FnMut(Duration),
        mut fetch: impl FnMut(Duration) -> std::result::Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<Value> {
        let remaining = || {
            limit
                .checked_sub(elapsed())
                .filter(|d| !d.is_zero())
                .ok_or(Error::Timeout { limit })
        };
        let service = self.name();
        let mut delay = retry_after(headers).unwrap_or_default();
        loop {
            if !delay.is_zero() {
                sleep(delay.min(remaining()?));
            }
            let response = fetch(remaining()?).map_err(|e| self.request_error(e, limit))?;
            delay = retry_after(response.headers())
                .unwrap_or_default()
                .max(POLL_INTERVAL);
            let raw = self.read_body(response, limit)?;
            let val: Value = serde_json::from_slice(&raw)
                .map_err(|e| Error::Conversion(format!("invalid {service} poll JSON: {e}")))?;
            remaining()?;
            let status = val.get("status").and_then(Value::as_str).unwrap_or("");
            match (self, status) {
                (_, "succeeded") | (Self::ContentUnderstanding, "Succeeded") => return Ok(val),
                (_, "failed") | (Self::ContentUnderstanding, "Failed") => {
                    let detail = val
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or(match self {
                            Self::DocumentIntelligence => "analysis operation failed",
                            Self::ContentUnderstanding => "content understanding operation failed",
                        });
                    return Err(Error::Conversion(format!("{service} failed: {detail}")));
                }
                (_, "running" | "notStarted")
                | (Self::ContentUnderstanding, "Running" | "NotStarted") => {}
                _ => {
                    return Err(Error::Conversion(format!(
                        "unexpected {service} operation status: {status}"
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn response(status: &str, retry_after: &str) -> Response<ureq::Body> {
        Response::builder()
            .header("Retry-After", retry_after)
            .body(ureq::Body::builder().data(format!(r#"{{"status":"{status}"}}"#)))
            .unwrap()
    }

    #[test]
    fn invalid_locations_fail_before_building_a_poll_request() {
        let mut headers = HeaderMap::new();
        for service in [Service::DocumentIntelligence, Service::ContentUnderstanding] {
            headers.clear();
            for location in [None, Some("https://other.example.org/job")] {
                if let Some(value) = location {
                    headers.insert("operation-location", value.parse().unwrap());
                }
                let result = service.poll_operation(
                    "https://example.org",
                    &headers,
                    Instant::now(),
                    Duration::from_secs(1),
                    |_| unreachable!(),
                );
                assert!(matches!(result, Err(Error::Conversion(_))));
            }
        }
    }

    #[test]
    fn redirect_bodies_are_never_analysis_results() {
        let mut redirect = response("succeeded", "0");
        *redirect.status_mut() = ureq::http::StatusCode::TEMPORARY_REDIRECT;
        let result = Service::DocumentIntelligence.read_body(redirect, Duration::from_secs(1));
        assert!(matches!(result, Err(Error::Conversion(_))));
    }

    #[test]
    fn both_services_can_succeed_after_sixty_polls() {
        for (service, pending, running, success) in [
            (
                Service::DocumentIntelligence,
                "notStarted",
                "running",
                "succeeded",
            ),
            (
                Service::ContentUnderstanding,
                "NotStarted",
                "Running",
                "Succeeded",
            ),
        ] {
            let elapsed = Cell::new(Duration::ZERO);
            let mut attempts = 0;
            let result = service
                .poll(
                    Duration::from_secs(120),
                    &HeaderMap::new(),
                    || elapsed.get(),
                    |delay| elapsed.set(elapsed.get() + delay),
                    |_| {
                        attempts += 1;
                        let status = match attempts {
                            1 => pending,
                            2..=60 => running,
                            _ => success,
                        };
                        Ok(response(status, "invalid"))
                    },
                )
                .unwrap();
            assert_eq!(result, serde_json::json!({ "status": success }));
            assert_eq!(attempts, 61);
            assert_eq!(elapsed.get(), Duration::from_secs(15));
        }
    }

    #[test]
    fn retry_after_and_request_time_share_one_budget() {
        let limit = Duration::from_secs(10);
        let elapsed = Cell::new(Duration::from_secs(1)); // Initial POST
        let mut budgets = Vec::new();
        let result = Service::ContentUnderstanding.poll(
            limit,
            response("Running", "2").headers(),
            || elapsed.get(),
            |delay| elapsed.set(elapsed.get() + delay),
            |remaining| {
                budgets.push(remaining);
                elapsed.set(elapsed.get() + Duration::from_secs(1));
                Ok(response("Running", "4"))
            },
        );
        assert!(matches!(result, Err(Error::Timeout { limit: actual }) if actual == limit));
        assert_eq!(budgets, [Duration::from_secs(7), Duration::from_secs(2)]);
        assert_eq!(elapsed.get(), limit);
    }

    #[test]
    fn expired_budget_prevents_first_poll() {
        let limit = Duration::from_secs(5);
        let result = Service::DocumentIntelligence.poll(
            limit,
            &HeaderMap::new(),
            || limit,
            |_| unreachable!(),
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(Error::Timeout { limit: actual }) if actual == limit));
    }

    #[test]
    fn transport_timeout_reports_the_original_limit() {
        let limit = Duration::from_secs(10);
        let result = Service::DocumentIntelligence.poll(
            limit,
            &HeaderMap::new(),
            || Duration::from_secs(9),
            |_| unreachable!(),
            |_| Err(ureq::Error::Timeout(ureq::Timeout::Global)),
        );
        assert!(matches!(result, Err(Error::Timeout { limit: actual }) if actual == limit));
    }

    #[test]
    fn late_success_does_not_bypass_the_deadline() {
        let limit = Duration::from_secs(10);
        let elapsed = Cell::new(Duration::ZERO);
        let result = Service::DocumentIntelligence.poll(
            limit,
            &HeaderMap::new(),
            || elapsed.get(),
            |_| unreachable!(),
            |_| {
                elapsed.set(limit);
                Ok(response("succeeded", "0"))
            },
        );
        assert!(matches!(result, Err(Error::Timeout { limit: actual }) if actual == limit));
    }

    #[test]
    fn failures_and_unknown_statuses_are_not_retried() {
        for (service, status, message) in [
            (
                Service::ContentUnderstanding,
                "Failed",
                "content understanding failed",
            ),
            (
                Service::DocumentIntelligence,
                "Running",
                "unexpected document intelligence operation status: Running",
            ),
        ] {
            let err = service
                .poll(
                    Duration::from_secs(1),
                    &HeaderMap::new(),
                    || Duration::ZERO,
                    |_| unreachable!(),
                    |_| Ok(response(status, "1")),
                )
                .unwrap_err();
            assert!(matches!(err, Error::Conversion(detail) if detail.contains(message)));
        }
    }
}
