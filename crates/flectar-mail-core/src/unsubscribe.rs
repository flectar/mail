//! List unsubscribe mechanics: RFC 8058 one-click HTTPS POST, with RFC 2369
//! mailto: and plain-browser fallbacks.
//!
//! One-click (RFC 8058) requires the sender to publish BOTH
//! `List-Unsubscribe: <https://…>` and
//! `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, signed by DKIM
//! ([`crate::mime::one_click_signed`]); the receiver then POSTs the field
//! `List-Unsubscribe=One-Click` to the HTTPS URI. The endpoint must complete
//! the unsubscribe without cookies, logins or redirects, so the client here
//! carries no cookie store and treats any non-2xx (including 3xx) as failure.

use crate::error::{CoreError, Result};
use crate::mime::unsubscribe_uris;
use crate::net::public_https;

/// Which mechanism the message's headers support, in preference order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsubscribePlan {
    /// HTTPS URI with a one-click List-Unsubscribe-Post marker.
    OneClick { url: String },
    /// mailto: fallback - send an unsubscribe request message.
    Mailto {
        to: String,
        subject: String,
        body: String,
    },
    /// Only a plain web URL: the user has to finish in the browser.
    Browser { url: String },
}

/// Decide how to unsubscribe from the raw List-Unsubscribe value. `one_click`
/// says the sender signed a one-click request
/// ([`crate::mime::one_click_signed`]). An account that only receives mail
/// (`can_email` false) can't send the request by mail. None when the header
/// contains no usable URI.
pub fn plan(list_unsubscribe: &str, one_click: bool, can_email: bool) -> Option<UnsubscribePlan> {
    let mut uris = unsubscribe_uris(list_unsubscribe);
    let web = uris
        .clone()
        .find(|u| has_scheme_prefix(u, "https://") || has_scheme_prefix(u, "http://"));

    // RFC 8058 is https-only; a one-click marker on an http:// URI is ignored.
    if one_click && let Some(url) = web.filter(|u| has_scheme_prefix(u, "https://")) {
        return Some(UnsubscribePlan::OneClick {
            url: url.to_string(),
        });
    }

    if can_email
        && let Some(m) = uris.find(|u| crate::mailto::is_mailto(u))
        && let Some(p) = parse_mailto(m)
    {
        return Some(p);
    }

    web.map(|url| UnsubscribePlan::Browser {
        url: url.to_owned(),
    })
}

fn has_scheme_prefix(uri: &str, prefix: &str) -> bool {
    uri.as_bytes()
        .get(..prefix.len())
        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// The request a List-Unsubscribe mailto asks for. Subject defaults to
/// "unsubscribe" (the RFC 2369 convention); body to the subject text, so list
/// processors that only read the body still trigger. Only the first address
/// is used: the message goes out without the user reviewing it.
fn parse_mailto(uri: &str) -> Option<UnsubscribePlan> {
    let message = crate::mailto::parse(uri)?;
    let to = message.to.into_iter().next()?.email;
    let subject = message.subject.unwrap_or_else(|| "unsubscribe".into());
    let body = message
        .body
        .filter(|body| !body.trim().is_empty())
        .unwrap_or_else(|| subject.clone());
    Some(UnsubscribePlan::Mailto { to, subject, body })
}

/// The form field the POST carries, as multipart/form-data: RFC 8058 section
/// 3.2 says it SHOULD be sent that way, and MAY be urlencoded.
const ONE_CLICK_BOUNDARY: &str = "flectar-one-click";
const ONE_CLICK_FORM: &str = "--flectar-one-click\r\nContent-Disposition: form-data; name=\"List-Unsubscribe\"\r\n\r\nOne-Click\r\n--flectar-one-click--\r\n";

/// Perform the RFC 8058 one-click POST. Success is a 2xx only: no redirects
/// are followed (the endpoint must not require them) and no cookies are sent.
pub async fn post_one_click(url: &str) -> Result<()> {
    let url = public_https::url(url)?;
    let client = public_https::client(&url).await?;
    let resp = client
        .post(url)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={ONE_CLICK_BOUNDARY}"),
        )
        .body(ONE_CLICK_FORM)
        .send()
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(CoreError::Network(format!(
            "one-click unsubscribe endpoint answered {status}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_click_needs_a_signed_request_and_https() {
        let p = plan(
            "<https://x.example/u?t=1>, <mailto:u@x.example>",
            true,
            true,
        );
        assert_eq!(
            p,
            Some(UnsubscribePlan::OneClick {
                url: "https://x.example/u?t=1".into()
            })
        );

        // The same header without a signed request: mailto wins over browser.
        let p = plan(
            "<https://x.example/u?t=1>, <mailto:u@x.example>",
            false,
            true,
        );
        assert!(matches!(p, Some(UnsubscribePlan::Mailto { .. })));

        // One-click marker on a plain http URL is ignored.
        let p = plan("<http://x.example/u>", true, true);
        assert_eq!(
            p,
            Some(UnsubscribePlan::Browser {
                url: "http://x.example/u".into()
            })
        );
    }

    #[test]
    fn mailto_parses_subject_and_body() {
        let p = plan(
            "<mailto:leave@list.example?subject=unsub%20me&body=please%20go>",
            false,
            true,
        );
        assert_eq!(
            p,
            Some(UnsubscribePlan::Mailto {
                to: "leave@list.example".into(),
                subject: "unsub me".into(),
                body: "please go".into(),
            })
        );
    }

    #[test]
    fn mailto_defaults() {
        let p = plan("<mailto:leave@list.example>", false, true);
        // An account that only receives mail can't send the request.
        assert_eq!(plan("<mailto:leave@list.example>", false, false), None);
        assert!(matches!(
            plan(
                "<mailto:leave@list.example>, <https://x.example/u>",
                false,
                false
            ),
            Some(UnsubscribePlan::Browser { .. })
        ));
        assert_eq!(
            p,
            Some(UnsubscribePlan::Mailto {
                to: "leave@list.example".into(),
                subject: "unsubscribe".into(),
                body: "unsubscribe".into(),
            })
        );
    }

    #[test]
    fn mailto_keeps_plus_addresses() {
        let p = plan(
            "<mailto:googlegroups-manage+123+unsubscribe@googlegroups.com?subject=Unsubscribe+me>",
            false,
            true,
        );
        assert_eq!(
            p,
            Some(UnsubscribePlan::Mailto {
                to: "googlegroups-manage+123+unsubscribe@googlegroups.com".into(),
                subject: "Unsubscribe+me".into(),
                body: "Unsubscribe+me".into(),
            })
        );
    }

    #[test]
    fn mailto_without_an_address_is_not_usable() {
        assert_eq!(plan("<mailto:?subject=unsubscribe>", false, true), None);
        assert_eq!(
            plan("<mailto:?subject=x>, <https://x.example/u>", false, true),
            Some(UnsubscribePlan::Browser {
                url: "https://x.example/u".into()
            })
        );
    }

    #[test]
    fn browser_fallback_and_empty() {
        assert_eq!(
            plan("<https://x.example/u>", false, true),
            Some(UnsubscribePlan::Browser {
                url: "https://x.example/u".into()
            })
        );
        assert_eq!(plan("nothing useful", false, true), None);
        // Bare (unbracketed) value from a sloppy sender still parses.
        assert!(matches!(
            plan("https://x.example/u", true, true),
            Some(UnsubscribePlan::OneClick { .. })
        ));
    }
}
