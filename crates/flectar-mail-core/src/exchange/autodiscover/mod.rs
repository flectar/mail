//! Finds the address of a mailbox's Exchange Web Services from its email
//! address with Autodiscover, asking where [MS-OXDISCO] 3.1.5 lists for a
//! client outside the organization's network: the address's domain and
//! `autodiscover.` with the domain over HTTPS, then where an unsigned GET
//! of `autodiscover.` and the domain over plain HTTP is sent on to, then
//! the server the domain's SRV record names. Each is asked with the plain
//! XML request Outlook sends ([MS-OXDSCLI]).
//!
//! Autodiscover takes the user's password, so the password goes only over
//! HTTPS with the certificate checked, only to a server that asks for it,
//! and only once to each. Servers in the address's own domain get it, as do
//! those of a domain a server that took the password sends the request on
//! to with another address. A plain HTTP answer or a DNS record could have
//! been forged, and a server may send the request on anywhere, so a server
//! in any other domain gets it only once the user agrees, as MS-OXDISCO
//! 3.1.5.4 asks. The user is asked about one domain at most.
//!
//! An account that signs in through its organization's sign-in page has
//! no password to give, and finds its server with [`v2`] instead.
//!
//! [MS-OXDISCO]: https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-oxdisco/
//! [MS-OXDSCLI]: https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-oxdscli/

mod pox;
#[cfg(test)]
mod tests;
pub mod v2;
#[cfg(test)]
mod v2_tests;

use super::{Client, Credentials, Endpoint, Read, auth, lock};
use crate::accounts::autoconfig::split_address;
use crate::error::{CoreError, Result};
use crate::net::dns;
use crate::net::proxy::{self, Owner, Route};
use futures::future::BoxFuture;
use hyper::StatusCode;
use hyper::body::Bytes;
use hyper::header::{self, HeaderMap};
use std::collections::HashSet;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;
use url::Url;

/// Where Autodiscover answers on a server, as Outlook and the EWS Managed
/// API ask for it.
const PATH: &str = "/autodiscover/autodiscover.xml";

/// The most times one search is sent on, by redirects and by answers that
/// name another address or URL, as the EWS Managed API allows
/// (`AutodiscoverMaxRedirections`).
const MAX_HOPS: usize = 10;

/// The most an answer may take. Answers list every mailbox the user may
/// open besides their own (MS-OXDSCLI 2.2.4.1.1.2.5).
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

/// How long the plain HTTP GET may take: as long as an Exchange server may
/// take to connect.
const REDIRECT_TIMEOUT: Duration = Duration::from_secs(30);

/// What Autodiscover found for a mailbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The address of the mailbox's web services.
    pub ews_url: String,
    /// The user's name, as the server gave it.
    pub display_name: Option<String>,
    /// The mailbox's primary address, as the server gave it.
    pub address: Option<String>,
}

/// Asks the user whether the password may go to a server in this domain,
/// which isn't the address's own: true to send it.
pub type Confirm<'a> = &'a (dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync);

/// Find the web services of `address`'s mailbox, signing in with
/// `credentials` where a server asks. `trusted_certificate_pem` holds
/// certificates the user imported, as PEM. `None` when no server answered
/// with them. An error when servers that asked to sign in turned the
/// password down, or asked for a way of signing in the app doesn't
/// support, and none answered.
pub async fn discover(
    address: &str,
    credentials: &Credentials,
    trusted_certificate_pem: &str,
    confirm: Confirm<'_>,
) -> Result<Option<Found>> {
    let wire = Wire::new(credentials, trusted_certificate_pem)?;
    discover_with(address, &wire, confirm).await
}

/// How a server answered a request without credentials.
#[derive(Debug)]
pub(crate) enum Probe {
    /// It asks to sign in in a way the app supports.
    SignIn,
    /// It asks to sign in in a way the app doesn't support, which the
    /// error tells.
    Unsupported(CoreError),
    /// It sends the request on to this address.
    Redirect(String),
    /// No Autodiscover there.
    Other,
}

/// How a server answered a request, signed in when it asked.
#[derive(Debug)]
pub(crate) enum Reply {
    /// Its answer.
    Answer(String),
    /// It sends the request on to this address.
    Redirect(String),
    /// No Autodiscover there.
    Other,
}

/// How a search reaches servers, which tests stand in for.
pub(crate) trait Transport: Sync {
    /// Ask the Autodiscover address `url` how it takes requests, without
    /// credentials.
    fn probe(&self, url: &Url) -> impl Future<Output = Result<Probe>> + Send;
    /// Post `body` to the Autodiscover address `url`, signing in when the
    /// server asks.
    fn post(&self, url: &Url, body: &str) -> impl Future<Output = Result<Reply>> + Send;
    /// Where an unsigned GET of the plain HTTP address `url` is sent on to.
    fn redirect(&self, url: &Url) -> impl Future<Output = Option<String>> + Send;
    /// The HTTPS server the SRV record of `domain`'s Autodiscover names.
    fn srv_host(&self, domain: &str) -> impl Future<Output = Option<String>> + Send;
}

pub(crate) async fn discover_with<T: Transport>(
    address: &str,
    transport: &T,
    confirm: Confirm<'_>,
) -> Result<Option<Found>> {
    let mut address = address.trim().to_owned();
    let (_, mut domain) = split_address(&address)
        .ok_or_else(|| CoreError::Exchange(format!("{address} isn't an email address")))?;
    let mut search = Search {
        transport,
        confirm,
        trusted: HashSet::from([site_of_domain(&domain)]),
        asked: None,
        hops: 0,
        tried: HashSet::new(),
        rejected: HashSet::new(),
        failure: None,
    };
    let mut addresses = HashSet::new();
    loop {
        addresses.insert(address.to_lowercase());
        match search.in_domain(&domain, &pox::request(&address)).await {
            Some(Step::Found(found)) => return Ok(Some(found)),
            Some(Step::Address(next)) => {
                let Some((_, next_domain)) = split_address(&next) else {
                    break;
                };
                if addresses.contains(&next.to_lowercase()) || !search.hop() {
                    break;
                }
                // The address comes from a server that took the password,
                // which vouches for its domain. The user still signs in
                // as before (MS-OXDSCLI 3.1.5.3 changes only the address
                // asked about).
                search.trusted.insert(site_of_domain(&next_domain));
                address = next;
                domain = next_domain;
            }
            None => break,
        }
    }
    search.failure.map_or(Ok(None), Err)
}

/// Where a search goes next.
enum Step {
    Found(Found),
    /// Ask about this address instead (Action redirectAddr).
    Address(String),
}

struct Search<'a, T> {
    transport: &'a T,
    confirm: Confirm<'a>,
    /// The domains whose servers get the password: the registrable domains
    /// of the addresses asked about and of servers the user agreed to.
    trusted: HashSet<String>,
    /// The domain the user was asked about, and the answer.
    asked: Option<(String, bool)>,
    hops: usize,
    /// The addresses already asked.
    tried: HashSet<Url>,
    /// The servers that turned the password down, which don't get it again.
    rejected: HashSet<String>,
    /// Why servers that asked to sign in didn't answer: a rejected password
    /// first, then another problem.
    failure: Option<CoreError>,
}

impl<T: Transport> Search<'_, T> {
    /// Ask where `domain`'s Autodiscover may be, in MS-OXDISCO's order.
    async fn in_domain(&mut self, domain: &str, body: &str) -> Option<Step> {
        for host in [domain.to_owned(), format!("autodiscover.{domain}")] {
            if let Ok(url) = Url::parse(&format!("https://{host}{PATH}"))
                && let Some(step) = self.ask(url, body).await
            {
                return Some(step);
            }
        }
        // MS-OXDISCO 3.1.5.4: the answer to a GET without credentials over
        // plain HTTP, which only its redirect counts from.
        if let Ok(http) = Url::parse(&format!("http://autodiscover.{domain}{PATH}"))
            && let Some(location) = self.transport.redirect(&http).await
            && let Some(url) = self.redirected(&http, &location)
            && let Some(step) = self.ask(url, body).await
        {
            return Some(step);
        }
        // MS-OXDISCO 3.1.5.3.
        if let Some(host) = self.transport.srv_host(domain).await
            && let Ok(url) = Url::parse(&format!("https://{host}{PATH}"))
            && let Some(step) = self.ask(url, body).await
        {
            return Some(step);
        }
        None
    }

    /// Ask at `url`, and where it sends the request on.
    async fn ask(&mut self, mut url: Url, body: &str) -> Option<Step> {
        loop {
            let host = url.host_str()?.to_owned();
            if self.rejected.contains(&host) || !self.tried.insert(url.clone()) {
                return None;
            }
            if !self.trusts(&url) {
                // The server is asked first, so the user is only asked
                // about one that takes sign-ins.
                match self.transport.probe(&url).await {
                    Ok(Probe::SignIn) => {
                        let site = site(&url)?;
                        if !self.agreed(&site).await {
                            return None;
                        }
                        self.trusted.insert(site);
                    }
                    Ok(Probe::Redirect(location)) => {
                        url = self.redirected(&url, &location)?;
                        continue;
                    }
                    Ok(Probe::Unsupported(error)) => {
                        self.failed(error);
                        return None;
                    }
                    Ok(Probe::Other) | Err(_) => return None,
                }
            }
            let reply = match self.transport.post(&url, body).await {
                Ok(reply) => reply,
                Err(error) => {
                    if matches!(error, CoreError::Auth(_)) {
                        self.rejected.insert(host);
                    }
                    self.failed(error);
                    return None;
                }
            };
            let answer = match reply {
                Reply::Answer(answer) => answer,
                Reply::Redirect(location) => {
                    url = self.redirected(&url, &location)?;
                    continue;
                }
                Reply::Other => return None,
            };
            match pox::parse(&answer)? {
                // Settings without web services come from a server that
                // isn't Exchange, as hosts that offer IMAP settings this
                // way are, so the search goes on rather than stopping as
                // MS-OXDISCO 3.1.5.4 says.
                pox::Answer::Settings(settings) => {
                    return Some(Step::Found(Found {
                        ews_url: settings.ews_url()?.to_owned(),
                        display_name: settings.display_name,
                        address: settings.address,
                    }));
                }
                pox::Answer::RedirectAddr(address) => return Some(Step::Address(address)),
                pox::Answer::RedirectUrl(target) => {
                    // Microsoft asks only that the address is HTTPS
                    // (Autodiscover's Action reference).
                    if !self.hop() {
                        return None;
                    }
                    url = url
                        .join(&target)
                        .ok()
                        .filter(|url| url.scheme() == "https")?;
                }
                pox::Answer::Error { code, message } => {
                    let message = message.unwrap_or_else(|| "no message".to_owned());
                    self.failed(CoreError::Exchange(format!(
                        "{host} couldn't give the settings: {message} (Autodiscover error {code})"
                    )));
                    return None;
                }
            }
        }
    }

    /// Where a redirect from `from` to `location` leads, when it's another
    /// HTTPS Autodiscover address, as the EWS Managed API takes redirects
    /// (`TryGetRedirectionResponse`).
    fn redirected(&mut self, from: &Url, location: &str) -> Option<Url> {
        let url = from.join(location.trim()).ok()?;
        let path = url.path().to_ascii_lowercase();
        let autodiscover = path.contains("/autodiscover/") && path.ends_with("/autodiscover.xml");
        (url.scheme() == "https" && autodiscover && self.hop()).then_some(url)
    }

    fn hop(&mut self) -> bool {
        self.hops += 1;
        self.hops <= MAX_HOPS
    }

    /// Whether the server of `url` gets the password without asking.
    fn trusts(&self, url: &Url) -> bool {
        url.scheme() == "https" && site(url).is_some_and(|site| self.trusted.contains(&site))
    }

    /// Whether the user agrees to sending the password to a server in
    /// `site`. Only the first domain is asked about.
    async fn agreed(&mut self, site: &str) -> bool {
        if let Some((asked, answer)) = &self.asked {
            return asked == site && *answer;
        }
        let answer = (self.confirm)(site.to_owned()).await;
        self.asked = Some((site.to_owned(), answer));
        answer
    }

    /// Note why a server didn't answer. A rejected password tells the most,
    /// then a problem of a server that asked to sign in. Others, as of
    /// servers that couldn't be reached, only mean Autodiscover isn't
    /// there.
    fn failed(&mut self, error: CoreError) {
        let tells_more = match error {
            CoreError::Auth(_) => !matches!(self.failure, Some(CoreError::Auth(_))),
            CoreError::Exchange(_) => self.failure.is_none(),
            _ => false,
        };
        if tells_more {
            self.failure = Some(error);
        }
    }
}

/// The registrable domain of `url`'s host, which the Public Suffix List
/// gives, or an IP address on its own.
fn site(url: &Url) -> Option<String> {
    match url.host()? {
        url::Host::Domain(name) => Some(site_of_domain(name)),
        url::Host::Ipv4(address) => Some(address.to_string()),
        url::Host::Ipv6(address) => Some(address.to_string()),
    }
}

fn site_of_domain(domain: &str) -> String {
    psl::domain_str(domain).unwrap_or(domain).to_owned()
}

/// Whether `domain`'s SRV record may be asked of the device's DNS. A proxy
/// can't answer it, so with one in the way the question would reveal the
/// domain outside it, and it's skipped, as account setup's other DNS
/// lookups are.
fn dns_allowed(domain: &str) -> bool {
    Url::parse(&format!("https://autodiscover.{domain}/"))
        .is_ok_and(|url| matches!(proxy::http_route(Owner::App, &url), Some(Route::Direct)))
}

/// The servers on the wire.
struct Wire<'a> {
    credentials: &'a Credentials,
    trusted_certificate_pem: &'a str,
    /// For the plain HTTP GET, which follows no redirect.
    http: reqwest::Client,
    /// The client the last probe went through, whose connection and way of
    /// signing in the next post to the same address takes on.
    probed: Mutex<Option<(Url, Client)>>,
}

impl<'a> Wire<'a> {
    fn new(credentials: &'a Credentials, trusted_certificate_pem: &'a str) -> Result<Self> {
        let http = proxy::http_builder(Owner::App)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(proxy::USER_AGENT)
            .build()
            .map_err(|error| CoreError::Network(error.to_string()))?;
        Ok(Self {
            credentials,
            trusted_certificate_pem,
            http,
            probed: Mutex::new(None),
        })
    }

    fn client(&self, url: &Url) -> Result<Client> {
        let probed = lock(&self.probed).take();
        if let Some((at, client)) = probed
            && at == *url
        {
            return Ok(client);
        }
        let endpoint = Endpoint {
            url: url.to_string(),
            trusted_certificate_pem: self.trusted_certificate_pem.to_owned(),
            owner: Owner::App,
        };
        Client::autodiscover(&endpoint, self.credentials.clone())
    }
}

impl Transport for Wire<'_> {
    async fn probe(&self, url: &Url) -> Result<Probe> {
        let client = self.client(url)?;
        let answer = client.probe().await?;
        let probe = if answer.status == StatusCode::UNAUTHORIZED {
            let offered = auth::challenges(&answer.headers);
            // Whether the client can sign in at all: Kerberos comes under
            // Negotiate, which is a way on its own.
            match auth::choose(&offered, false) {
                Some(_) => Probe::SignIn,
                None => Probe::Unsupported(client.unsupported(&offered)),
            }
        } else {
            redirect_of(answer.status, &answer.headers).map_or(Probe::Other, Probe::Redirect)
        };
        *lock(&self.probed) = Some((url.clone(), client));
        Ok(probe)
    }

    async fn post(&self, url: &Url, body: &str) -> Result<Reply> {
        let client = self.client(url)?;
        let answer = client
            .post(
                &Bytes::from(body.to_owned()),
                Read::Whole(MAX_ANSWER_BYTES),
                None,
            )
            .await?;
        if answer.status.is_success() {
            return Ok(String::from_utf8(answer.body).map_or(Reply::Other, Reply::Answer));
        }
        Ok(redirect_of(answer.status, &answer.headers).map_or(Reply::Other, Reply::Redirect))
    }

    async fn redirect(&self, url: &Url) -> Option<String> {
        let response = self
            .http
            .get(url.clone())
            .timeout(crate::net::timeouts::scaled(REDIRECT_TIMEOUT))
            .send()
            .await
            .ok()?;
        redirect_of(response.status(), response.headers())
    }

    async fn srv_host(&self, domain: &str) -> Option<String> {
        if !dns_allowed(domain) {
            return None;
        }
        // Microsoft: only records of an SSL endpoint, which the EWS
        // Managed API takes to be port 443.
        let service = dns::service_on_port("_autodiscover._tcp", domain, 443).await?;
        Some(service.target)
    }
}

/// The Location of a redirect.
fn redirect_of(status: StatusCode, headers: &HeaderMap) -> Option<String> {
    if !status.is_redirection() {
        return None;
    }
    let location = headers.get(header::LOCATION)?.to_str().ok()?;
    Some(location.to_owned())
}
