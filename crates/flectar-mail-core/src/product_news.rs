//! News about Flectar Mail by email, for people who ask for it in About in
//! Settings. flectar.com gets their address and nothing else, and mails a
//! link to it that has to be opened before any news comes.
//!
//! flectar.com isn't asked who gets the news: its answer would tell anyone
//! about any address. So the app never learns whether the link was opened,
//! and only the settings of this device say which address it gave.

use crate::carddav::vcard::usable_email;
use crate::net::proxy::{self, Owner};
use reqwest::StatusCode;
use std::time::Duration;

/// Where flectar.com takes an address.
const NEWS_URL: &str = "https://flectar.com/api/mail/news";

/// Why no link is on its way to an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewsError {
    /// flectar.com can't send mail to it.
    Address,
    /// flectar.com couldn't be reached, or takes no address now.
    Unreachable,
}

/// The address the user typed, or `None` when mail from flectar.com can't get
/// to it.
pub fn address(typed: &str) -> Option<&str> {
    let address = typed.trim();
    // A domain without a dot is a computer in a network of its own, or it
    // lacks its ending.
    let (_, domain) = address.rsplit_once('@')?;
    (domain.contains('.') && usable_email(address)).then_some(address)
}

/// Ask flectar.com to send the news to `address`.
pub async fn ask(address: &str) -> Result<(), NewsError> {
    ask_at(NEWS_URL, address).await
}

async fn ask_at(url: &str, address: &str) -> Result<(), NewsError> {
    let unreachable = |error: reqwest::Error| {
        tracing::info!(%error, "the address for the news didn't get to flectar.com");
        NewsError::Unreachable
    };
    let client = proxy::http_builder(Owner::App)
        // Nothing about the version, the device or its user goes along.
        .user_agent("Flectar Mail")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        // The address goes to flectar.com only.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(unreachable)?;
    let response = client
        .post(url)
        .json(&serde_json::json!({ "email": address }))
        .send()
        .await
        .map_err(unreachable)?;
    match response.status() {
        status if status.is_success() => Ok(()),
        StatusCode::BAD_REQUEST => Err(NewsError::Address),
        status => {
            tracing::info!(%status, "flectar.com didn't take the address for the news");
            Err(NewsError::Unreachable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::test_server::{ok, server};
    use serde_json::json;

    #[test]
    fn only_an_address_that_mail_can_get_to_is_sent() {
        assert_eq!(address(" ada@example.com\n"), Some("ada@example.com"));
        assert_eq!(
            address("ada+news@mail.example.co.uk"),
            Some("ada+news@mail.example.co.uk")
        );
        for typed in [
            "",
            "ada",
            "@example.com",
            "ada@",
            "ada@example",
            "ada example@example.com",
            "ada@example.com, bob@example.com",
            "Ada <ada@example.com>",
        ] {
            assert_eq!(address(typed), None, "{typed:?}");
        }
    }

    #[tokio::test]
    async fn flectar_com_gets_the_address_and_nothing_else() {
        let (origin, requests) = server(|_, _| ok(json!({ "ok": true }))).await;
        let url = format!("{origin}/api/mail/news");
        assert_eq!(ask_at(&url, "ada@example.com").await, Ok(()));

        let requests = requests.lock().unwrap();
        let [request] = requests.as_slice() else {
            panic!("one request, not {}", requests.len());
        };
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/api/mail/news");
        assert_eq!(request.json(), json!({ "email": "ada@example.com" }));
        assert_eq!(request.headers["user-agent"], "Flectar Mail");
        // What any request carries, and no cookie, language or device.
        let mut headers: Vec<_> = request.headers.keys().map(String::as_str).collect();
        headers.sort_unstable();
        headers.retain(|name| *name != "accept-encoding");
        assert_eq!(
            headers,
            [
                "accept",
                "content-length",
                "content-type",
                "host",
                "user-agent"
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_address_is_told_from_a_server_that_takes_none() {
        for (status, answer) in [
            (400, NewsError::Address),
            (404, NewsError::Unreachable),
            (429, NewsError::Unreachable),
            (502, NewsError::Unreachable),
        ] {
            let (origin, _) = server(move |_, _| (status, Vec::new(), "{}".into())).await;
            let asked = ask_at(&origin, "ada@example.com").await;
            assert_eq!(asked, Err(answer), "{status}");
        }
    }

    #[tokio::test]
    async fn the_address_follows_no_redirect() {
        let (elsewhere, passed_on) = server(|_, _| ok(json!({ "ok": true }))).await;
        let (origin, _) = server(move |_, _| {
            let to = ("Location", elsewhere.clone());
            (307, vec![to], String::new())
        })
        .await;
        let asked = ask_at(&origin, "ada@example.com").await;
        assert_eq!(asked, Err(NewsError::Unreachable));
        assert!(passed_on.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_server_that_is_not_there_is_unreachable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let asked = ask_at(&origin, "ada@example.com").await;
        assert_eq!(asked, Err(NewsError::Unreachable));
    }
}
