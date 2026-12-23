//! Autodiscover v2, which names a mailbox's Exchange Web Services without
//! a sign-in: a GET of `/autodiscover/autodiscover.json` with the address
//! and the protocol, which a server answers with JSON such as
//! `{"Protocol":"EWS","Url":"https://mail.example.com/EWS/Exchange.asmx"}`.
//! Exchange Server answers it from Exchange 2013 CU19 on, without a
//! sign-in ("Resolve interaction issues between Teams and Exchange
//! Server"), so an account that signs in through its organization's
//! sign-in page finds its server with it, as Outlook for iOS and Android
//! do with Exchange Server ("Using hybrid Modern Authentication with
//! Outlook for iOS and Android").
//!
//! It's asked of the address's domain and `autodiscover.` with the domain,
//! over HTTPS with the certificate checked, as the plain XML search starts.
//! It sends nothing but the address, so where a server sends the request
//! on is followed without asking, to HTTPS Autodiscover v2 addresses only.

use super::super::connection::{self, Connection, Sent};
use super::super::{Endpoint, Server};
use super::{MAX_HOPS, Reply, redirect_of};
use crate::accounts::autoconfig::split_address;
use crate::error::{CoreError, Result};
use crate::net;
use crate::net::proxy::Owner;
use http_body_util::Full;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request};
use std::collections::HashSet;
use std::future::Future;
use tokio_rustls::TlsConnector;
use url::Url;

/// Where Autodiscover v2 answers on a server.
const PATH: &str = "/autodiscover/autodiscover.json";

/// The most an answer may take. It names one address.
const MAX_ANSWER_BYTES: usize = 64 * 1024;

/// Find the address of the web services of `address`'s mailbox with
/// Autodiscover v2, which needs no sign-in. `trusted_certificate_pem` holds
/// certificates the user imported, as PEM. `None` when no server named
/// them.
pub async fn discover(address: &str, trusted_certificate_pem: &str) -> Result<Option<String>> {
    discover_with(address, &Wire::new(trusted_certificate_pem)?).await
}

/// How a search reaches servers, which tests stand in for.
pub(crate) trait Transport: Sync {
    /// GET the Autodiscover v2 address `url`, without credentials.
    fn get(&self, url: &Url) -> impl Future<Output = Result<Reply>> + Send;
}

pub(crate) async fn discover_with<T: Transport>(
    address: &str,
    transport: &T,
) -> Result<Option<String>> {
    let address = address.trim();
    let (_, domain) = split_address(address)
        .ok_or_else(|| CoreError::Exchange(format!("{address} isn't an email address")))?;
    let mut search = Search {
        transport,
        hops: 0,
        tried: HashSet::new(),
    };
    for host in [domain.clone(), format!("autodiscover.{domain}")] {
        let Ok(mut url) = Url::parse(&format!("https://{host}{PATH}")) else {
            continue;
        };
        url.query_pairs_mut()
            .append_pair("Email", address)
            .append_pair("Protocol", "EWS");
        if let Some(found) = search.ask(url).await {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

struct Search<'a, T> {
    transport: &'a T,
    hops: usize,
    /// The addresses already asked.
    tried: HashSet<Url>,
}

impl<T: Transport> Search<'_, T> {
    /// Ask at `url`, and where it sends the request on. Servers that can't
    /// be reached, or answer otherwise, only mean Autodiscover v2 isn't
    /// there.
    async fn ask(&mut self, mut url: Url) -> Option<String> {
        loop {
            if !self.tried.insert(url.clone()) {
                return None;
            }
            match self.transport.get(&url).await.ok()? {
                Reply::Answer(answer) => return web_services(&answer),
                Reply::Redirect(location) => url = self.redirected(&url, &location)?,
                Reply::Other => return None,
            }
        }
    }

    /// Where a redirect from `from` to `location` leads, when it's another
    /// HTTPS Autodiscover v2 address, as Exchange Online sends the request
    /// on to an organization's own servers.
    fn redirected(&mut self, from: &Url, location: &str) -> Option<Url> {
        let url = from.join(location.trim()).ok()?;
        let path = url.path().to_ascii_lowercase();
        let autodiscover = path.ends_with(PATH) || path.contains(&format!("{PATH}/"));
        self.hops += 1;
        (url.scheme() == "https" && autodiscover && self.hops <= MAX_HOPS).then_some(url)
    }
}

/// The web services' address an answer names: an HTTPS address of a
/// server, for the EWS protocol asked about.
pub(crate) fn web_services(answer: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Answer {
        protocol: String,
        url: String,
    }
    let answer: Answer = serde_json::from_str(answer).ok()?;
    let url = answer.url.trim();
    (answer.protocol.eq_ignore_ascii_case("EWS") && Endpoint::check_url(url).is_ok())
        .then(|| url.to_owned())
}

/// The servers on the wire, reached as Exchange Web Services are.
pub(super) struct Wire<'a> {
    trusted_certificate_pem: &'a str,
    connector: TlsConnector,
}

impl<'a> Wire<'a> {
    pub(super) fn new(trusted_certificate_pem: &'a str) -> Result<Self> {
        Ok(Self {
            trusted_certificate_pem,
            connector: net::tls::http1_connector(trusted_certificate_pem)?,
        })
    }
}

impl Transport for Wire<'_> {
    async fn get(&self, url: &Url) -> Result<Reply> {
        let server = Server::new(&Endpoint {
            url: url.to_string(),
            trusted_certificate_pem: self.trusted_certificate_pem.to_owned(),
            owner: Owner::App,
        })?;
        let mut connection = Connection::open(&server, &self.connector).await?;
        let mut request = Request::new(Full::default());
        *request.method_mut() = Method::GET;
        *request.uri_mut() = server.target.clone();
        let headers = request.headers_mut();
        headers.insert(
            header::HOST,
            HeaderValue::from_str(&server.authority).expect("a URL's host is a valid header"),
        );
        headers.insert(
            header::USER_AGENT,
            HeaderValue::from_static(net::proxy::USER_AGENT),
        );
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        let Sent::Answered(response) = connection.send(request).await? else {
            return Ok(Reply::Other);
        };
        let status = response.status();
        if !status.is_success() {
            return Ok(
                redirect_of(status, response.headers()).map_or(Reply::Other, Reply::Redirect)
            );
        }
        let body = connection::read_body(
            response.into_body(),
            MAX_ANSWER_BYTES,
            "Autodiscover answer",
        )
        .await?;
        Ok(String::from_utf8(body).map_or(Reply::Other, Reply::Answer))
    }
}
