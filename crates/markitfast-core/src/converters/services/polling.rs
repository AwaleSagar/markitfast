//! Deadline-based polling shared by the Azure analysis services.

use std::time::Duration;

use serde_json::Value;
use ureq::http::{HeaderMap, Response};

use super::MAX_SERVICE_HTTP_BYTES;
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
        crate::limits::read_bounded(response.into_body().into_reader(), MAX_SERVICE_HTTP_BYTES)
            .map_err(|e| match e {
                Error::Io(io) => self.request_error(io.into(), limit),
                other => other,
            })
    }

    /// Measure elapsed time from the initial POST, including all waits and GETs.
    pub(super) fn poll(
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
