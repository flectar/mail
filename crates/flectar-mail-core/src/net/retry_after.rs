//! How long an HTTP server asked to wait before the next request: its
//! Retry-After field (RFC 9110 section 10.2.3), in seconds or as a date.

use crate::error::{CoreError, LimitKind};
use crate::sync::server_wait::now;
use chrono::{DateTime, NaiveDateTime, Utc};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// The wait a response's Retry-After field names, if it names one.
pub fn of(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    parse(value, Utc::now())
}

/// The wait `value` names at `now`: a number of seconds, or a date in any
/// of HTTP's three formats. A date that has passed is no wait at all.
pub fn parse(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    until(date(value)?, now)
}

/// The wait from `now` until `at`.
pub fn until(at: DateTime<Utc>, now: DateTime<Utc>) -> Option<Duration> {
    Some((at - now).to_std().unwrap_or(Duration::ZERO))
}

fn date(value: &str) -> Option<DateTime<Utc>> {
    // IMF-fixdate, "Sun, 06 Nov 1994 08:49:37 GMT", the one servers send.
    if let Ok(date) = DateTime::parse_from_rfc2822(value) {
        return Some(date.with_timezone(&Utc));
    }
    // The obsolete RFC 850 and asctime formats recipients still accept:
    // "Sunday, 06-Nov-94 08:49:37 GMT" and "Sun Nov  6 08:49:37 1994".
    ["%A, %d-%b-%y %H:%M:%S GMT", "%a %b %e %H:%M:%S %Y"]
        .into_iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())
        .map(|date| date.and_utc())
}

/// The wait a calendar or contacts server named, for the connection it
/// told: until it is over, no further request goes out.
#[derive(Debug, Default)]
pub(crate) struct NamedWait(Mutex<Option<Named>>);

#[derive(Debug, Clone)]
struct Named {
    until: Instant,
    service: String,
    kind: LimitKind,
    detail: String,
}

impl NamedWait {
    /// The server's word to wait, while the wait it named goes on.
    pub fn goes_on(&self) -> Option<CoreError> {
        let named = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let named = named.as_ref()?;
        let left = named.until.checked_duration_since(now())?;
        (!left.is_zero()).then(|| CoreError::RateLimited {
            service: named.service.clone(),
            kind: named.kind,
            retry_after: Some(left),
            detail: named.detail.clone(),
        })
    }

    /// Whether `response` asks to wait: 429 (RFC 6585 section 4), or 503
    /// that says how long (RFC 9110 section 15.6.4), or 403 that does. A 503
    /// that doesn't is any other server error, and a 403 a refusal.
    pub fn asked_by(&self, response: &reqwest::Response) -> Option<CoreError> {
        let wait = of(response.headers());
        let kind = match (response.status().as_u16(), wait) {
            (429, _) | (403, Some(_)) => LimitKind::Requests,
            (503, Some(_)) => LimitKind::Busy,
            _ => return None,
        };
        let service = response.url().host_str().unwrap_or_default().to_owned();
        let detail = format!("HTTP {}", response.status().as_u16());
        if let Some(wait) = wait {
            let most = crate::sync::pacing::NAMED_MOST;
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Named {
                until: now() + wait.min(most),
                service: service.clone(),
                kind,
                detail: detail.clone(),
            });
        }
        Some(CoreError::RateLimited {
            service,
            kind,
            retry_after: wait,
            detail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("1994-11-06T08:49:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn seconds_and_dates_in_every_http_format() {
        assert_eq!(parse("120", now()), Some(Duration::from_secs(120)));
        assert_eq!(parse(" 0 ", now()), Some(Duration::ZERO));
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(parse(date, now()), Some(Duration::from_secs(37)), "{date}");
        }
    }

    #[test]
    fn a_passed_date_is_no_wait_and_nonsense_none() {
        assert_eq!(
            parse("Sat, 05 Nov 1994 08:49:37 GMT", now()),
            Some(Duration::ZERO)
        );
        assert_eq!(parse("soon", now()), None);
        assert_eq!(parse("", now()), None);
        assert_eq!(parse("-5", now()), None);
        assert_eq!(parse("1.5", now()), None);
        // Too many seconds to count is a very long wait, which callers cap.
        assert_eq!(
            parse("99999999999999999999999", now()),
            Some(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn a_refusal_asks_to_wait_when_it_says_how_long() {
        let answer = |status: u16, wait: Option<&str>| {
            let mut answer = hyper::Response::builder().status(status);
            if let Some(wait) = wait {
                answer = answer.header("Retry-After", wait);
            }
            let named = NamedWait::default();
            let asked = named.asked_by(&answer.body("").unwrap().into()).is_some();
            (asked, named.goes_on().is_some())
        };
        assert_eq!(answer(403, Some("30")), (true, true));
        assert_eq!(answer(403, None), (false, false));
        assert_eq!(answer(429, None), (true, false));
        assert_eq!(answer(503, Some("30")), (true, true));
        assert_eq!(answer(503, None), (false, false));
    }

    #[test]
    fn the_field_of_a_response() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(of(&headers), None);
        headers.insert(reqwest::header::RETRY_AFTER, "30".parse().unwrap());
        assert_eq!(of(&headers), Some(Duration::from_secs(30)));
    }
}
