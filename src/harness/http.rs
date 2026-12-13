//! Sending a JSON request to a model API, with retries for the failures worth retrying.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Error, Result, anyhow};
use ureq::http;

use crate::text::head;

const MAX_ATTEMPTS: u32 = 5;
const FIRST_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Error bodies are short; this only guards against a runaway response.
const MAX_ERROR_BODY_BYTES: u64 = 1 << 20;

/// How one attempt at a request failed.
#[derive(Debug)]
pub enum Failure {
    /// Worth another attempt: rate limits, overloads, server errors, dropped connections.
    /// `after` is how long the server asked us to wait, if it said.
    Retry { error: Error, after: Option<Duration> },
    /// Another attempt would fail the same way.
    Fatal(Error),
}

impl Failure {
    pub fn retry(error: impl Into<Error>) -> Self {
        Failure::Retry { error: error.into(), after: None }
    }

    pub fn fatal(error: impl Into<Error>) -> Self {
        Failure::Fatal(error.into())
    }
}

/// Request timeout, overload, rate limit and server errors.
pub fn is_retryable_status(status: u64) -> bool {
    matches!(status, 408 | 409 | 429 | 500..=599)
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).build().new_agent()
}

/// POST `body` to `url`. A 2xx response is returned for the caller to read; any other status
/// becomes a Failure that says whether to retry. `api` names the service in errors.
pub fn post_json(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    deadline: Option<Instant>,
    api: &str,
) -> Result<http::Response<ureq::Body>, Failure> {
    let mut request = agent.post(url).header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let timeout = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let response = request
        .config()
        .timeout_global(timeout)
        .build()
        .send(body)
        .map_err(|error| Failure::retry(anyhow!("{api} request failed: {error}")))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::trim);
    let retry = match header("x-should-retry") {
        Some("true") => true,
        Some("false") => false,
        _ => is_retryable_status(u64::from(status)),
    };
    let after = header("retry-after")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64);
    let text = response.into_body().into_with_config().limit(MAX_ERROR_BODY_BYTES).read_to_string().unwrap_or_default();
    let error = anyhow!("{api} returned {status}: {}", head(text.trim(), 500));
    Err(if retry { Failure::Retry { error, after } } else { Failure::Fatal(error) })
}

/// Run `attempt` until it succeeds or fails for good, it has run MAX_ATTEMPTS times, or the
/// next wait would end past the deadline. Waits back off exponentially unless the server
/// said how long to wait.
pub fn with_retries<T>(deadline: Option<Instant>, mut attempt: impl FnMut() -> Result<T, Failure>) -> Result<T> {
    let mut backoff = FIRST_BACKOFF;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let (error, after) = match attempt() {
            Ok(value) => return Ok(value),
            Err(Failure::Fatal(error)) => return Err(error),
            Err(Failure::Retry { error, after }) => (error, after),
        };
        let wait = after.unwrap_or(backoff).min(MAX_BACKOFF);
        let out_of_time = deadline.is_some_and(|deadline| Instant::now() + wait >= deadline);
        if attempts >= MAX_ATTEMPTS || out_of_time {
            return Err(error.context(format!("gave up after {attempts} attempt(s)")));
        }
        println!("  {error:#}; retrying in {:.0}s", wait.as_secs_f64());
        thread::sleep(wait);
        backoff = backoff.saturating_mul(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Failure {
        Failure::Retry { error: anyhow!("overloaded"), after: Some(Duration::ZERO) }
    }

    #[test]
    fn retries_transient_failures_until_one_succeeds() {
        let mut calls = 0;
        let result = with_retries(None, || {
            calls += 1;
            if calls < 3 { Err(now()) } else { Ok(calls) }
        });
        assert_eq!(result.unwrap(), 3);
    }

    #[test]
    fn stops_at_a_fatal_failure_or_after_the_last_attempt() {
        let mut calls = 0;
        let error = with_retries::<()>(None, || {
            calls += 1;
            Err(Failure::fatal(anyhow!("bad request")))
        })
        .unwrap_err();
        assert_eq!((calls, error.to_string()), (1, "bad request".to_string()));

        let error = with_retries::<()>(None, || Err(now())).unwrap_err();
        assert_eq!(format!("{error:#}"), format!("gave up after {MAX_ATTEMPTS} attempt(s): overloaded"));
    }

    #[test]
    fn does_not_wait_past_the_deadline() {
        let mut calls = 0;
        let deadline = Instant::now() + Duration::from_secs(1);
        let error = with_retries::<()>(Some(deadline), || {
            calls += 1;
            Err(Failure::retry(anyhow!("overloaded")))
        })
        .unwrap_err();
        assert_eq!(calls, 1, "the 2s backoff would end past the deadline");
        assert!(format!("{error:#}").starts_with("gave up after 1 attempt(s)"));
    }

    #[test]
    fn classifies_statuses() {
        for status in [408, 409, 429, 500, 529] {
            assert!(is_retryable_status(status), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 413] {
            assert!(!is_retryable_status(status), "{status}");
        }
    }
}
