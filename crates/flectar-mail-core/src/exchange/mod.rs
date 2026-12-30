//! Exchange Server accounts over Exchange Web Services (EWS), for the
//! servers companies run themselves (#809). Microsoft 365 accounts use IMAP
//! and Microsoft Graph instead.
//!
//! This part connects and signs in: SOAP requests over HTTPS on HTTP/1.1
//! connections, which Kerberos ([`kerberos`]) or NTLM signs in one at a
//! time ([MS-NTHT]), with Basic when the server offers nothing else, with
//! an OAuth token from the organization's sign-in page ([`oauth`]), or with
//! the Kerberos sign-in the computer holds ([`device`]).
//! [`autodiscover`] finds the address of a mailbox's web services,
//! [`mail`] reads the mailbox, and [`calendar`] its calendars.
//!
//! [MS-NTHT]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-ntht/

#[cfg(test)]
mod account_tests;
mod auth;
pub mod autodiscover;
pub(crate) mod calendar;
pub(crate) mod changes;
mod channel_bindings;
mod connection;
pub mod device;
#[cfg(test)]
mod device_tests;
mod kerberos;
#[cfg(test)]
mod kerberos_tests;
pub(crate) mod mail;
pub(crate) mod notifications;
mod ntlm;
pub mod oauth;
// Not used by an account yet.
#[cfg(test)]
mod oauth_tests;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod owa;
mod soap;
#[cfg(test)]
mod test_adfs;
#[cfg(test)]
pub(crate) mod test_mailbox;
#[cfg(test)]
pub(crate) mod test_server;
#[cfg(test)]
mod tests;
pub(crate) mod time_zone;
mod xml;

pub(crate) use soap::{Problem, TOO_LARGE, server_words};

use crate::error::{CoreError, LimitKind, Result};
use crate::net;
use crate::net::proxy::Owner;
use auth::Scheme;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use connection::{Connection, Sent};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use kerberos::Kerberos;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio_rustls::TlsConnector;

/// What the app says of a server that answers a request with no more than a
/// status that passes, between its name and the status.
const UNAVAILABLE: &str = " is unavailable for now (";

/// How long a signed-in connection waits for the next request: well short
/// of the two minutes after which IIS closes an idle connection, so a
/// request rarely meets one that's closing.
const MAX_IDLE: Duration = Duration::from_secs(30);

/// How many idle connections a client keeps.
const MAX_IDLE_CONNECTIONS: usize = 2;

/// How many connections one request may open. A server that closed a kept
/// connection gets a new one, and one that closes every connection after an
/// answer, which leaves NTLM no way to finish, gets an error rather than
/// sign-ins without end.
const MAX_NEW_CONNECTIONS: usize = 3;

/// The most of a 401 answer's body that is read, which has to be read to
/// the end for the connection to carry the next sign-in message.
const CHALLENGE_BODY_LIMIT: usize = 64 * 1024;

/// The most a sign-in check's answer may take. It holds one folder id.
const SIGN_IN_ANSWER_LIMIT: usize = 64 * 1024;

/// Saves, to stable storage, that a request that mustn't run twice, such
/// as a send, may reach the server from here on (see [`Client::call_once`]).
pub(crate) type BeforeSend<'a> = &'a (dyn Fn() -> crate::smtp::BeforeEnd + Send + Sync);

/// Where an Exchange account's web services are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The address of Exchange Web Services, such as
    /// `https://mail.example.com/EWS/Exchange.asmx`.
    pub url: String,
    /// Certificates the user imported for this account, as PEM.
    pub trusted_certificate_pem: String,
    /// Whose proxy settings the connections follow.
    pub owner: Owner,
}

/// The address of Exchange Web Services as the user typed it, completed: a
/// server's name alone gets `https://` and the path Exchange serves them at,
/// `/EWS/Exchange.asmx`.
pub fn web_services_url(typed: &str) -> Result<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(CoreError::Auth(
            "the address of Exchange Web Services is required".into(),
        ));
    }
    let invalid = || CoreError::Exchange(format!("{typed} isn't a server address"));
    let mut url = if typed.contains("://") {
        url::Url::parse(typed)
    } else {
        url::Url::parse(&format!("https://{typed}"))
    }
    .map_err(|_| invalid())?;
    if url.path() == "/" && url.query().is_none() {
        url.set_path("/EWS/Exchange.asmx");
    }
    Endpoint::check_url(url.as_str())?;
    Ok(url.into())
}

impl Endpoint {
    /// Whether Exchange Web Services can be at `url`: an https:// address of
    /// a server.
    pub fn check_url(url: &str) -> Result<()> {
        Server::new(&Endpoint {
            url: url.to_owned(),
            trusted_certificate_pem: String::new(),
            owner: Owner::App,
        })
        .map(drop)
    }
}

/// The user name and password of an Exchange account. The user name is a
/// user principal name such as `ana@example.com`, or `DOMAIN\ana`.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credentials")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// Hands out the OAuth access tokens a client signs in with.
#[async_trait::async_trait]
pub trait Tokens: Send + Sync {
    /// A token to sign in with. `rejected` is one the server just turned
    /// down, which mustn't come back.
    async fn access_token(&self, rejected: Option<&str>) -> Result<String>;
}

/// How a client signs in.
enum SignIn {
    /// With a user name and password, over Kerberos, NTLM or Basic as the
    /// server asks.
    Password(Credentials),
    /// With an OAuth access token, as a Bearer token (RFC 6750 2.1).
    Token(Arc<dyn Tokens>),
    /// With the Kerberos sign-in the computer holds for a principal.
    Device(device::Device),
}

/// Where requests go, from an endpoint.
struct Server {
    url: url::Url,
    /// The server's name or address, for TLS and the proxy.
    host: String,
    /// The host with the port unless it's 443, for the Host header and
    /// messages.
    authority: String,
    /// The path and query that requests ask for.
    target: Uri,
    /// The service principal name sign-ins name: `HTTP/` and the host
    /// name, without the port, the form IIS checks with Extended Protection
    /// and Kerberos asks a ticket for.
    spn: String,
    owner: Owner,
}

impl Server {
    fn new(endpoint: &Endpoint) -> Result<Self> {
        let invalid = || CoreError::Exchange(format!("{} isn't a server address", endpoint.url));
        let url = url::Url::parse(endpoint.url.trim()).map_err(|_| invalid())?;
        if url.scheme() != "https" {
            return Err(CoreError::Exchange(
                "Exchange Web Services need an https:// address, so the password never goes out unprotected"
                    .into(),
            ));
        }
        // It would be kept, and sent to other devices, with the address.
        if !url.username().is_empty() || url.password().is_some() {
            return Err(CoreError::Exchange(
                "the address of Exchange Web Services can't hold a user name or password".into(),
            ));
        }
        let host = match url.host() {
            // A DNS name takes at most 255 octets (RFC 1035 2.3.4), which
            // is 253 characters written out.
            Some(url::Host::Domain(name)) if name.len() <= 253 => name.to_owned(),
            Some(url::Host::Ipv4(address)) => address.to_string(),
            Some(url::Host::Ipv6(address)) => address.to_string(),
            _ => return Err(invalid()),
        };
        let mut authority = url.host_str().unwrap_or_default().to_owned();
        if let Some(port) = url.port() {
            authority.push_str(&format!(":{port}"));
        }
        let target = url[url::Position::BeforePath..url::Position::AfterQuery]
            .parse()
            .map_err(|_| invalid())?;
        Ok(Self {
            spn: format!("HTTP/{host}"),
            url,
            host,
            authority,
            target,
            owner: endpoint.owner,
        })
    }
}

/// What a client's requests go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Service {
    /// Exchange Web Services, which ask every request without credentials
    /// to sign in.
    Ews,
    /// Autodiscover, whose address may also send the request on, or have no
    /// service at all.
    Autodiscover,
}

/// A client of one Exchange account's web services. Between requests it
/// keeps up to two signed-in connections.
pub struct Client {
    server: Server,
    service: Service,
    /// How it signs in.
    access: SignIn,
    connector: TlsConnector,
    /// Connections waiting for a request, with when they began to wait.
    idle: Mutex<Vec<(Connection, Instant)>>,
    /// How the server asks to sign in, once a request found out.
    scheme: Mutex<Option<Scheme>>,
    /// The way of signing in the server offered besides Kerberos, for when
    /// Kerberos can't sign in.
    fallback: Mutex<Option<Scheme>>,
    /// Where requests go, for a client of notifications.
    affinity: Option<Affinity>,
}

/// How much of an answer a request reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    /// All of it, up to this many bytes.
    Whole(usize),
    /// The body of a successful answer as it comes, which may take as long
    /// as the server keeps it open ([`Client::stream`]). An answer that
    /// failed is read whole, up to [`FAULT_LIMIT`].
    Stream,
}

impl Read {
    /// The most of an answer read whole.
    fn limit(self) -> usize {
        match self {
            Read::Whole(max_bytes) => max_bytes,
            Read::Stream => FAULT_LIMIT,
        }
    }
}

/// The most of a failed answer to a streamed request that is read: a SOAP
/// fault or a response message that turned the request down.
const FAULT_LIMIT: usize = 64 * 1024;

/// An answer, read in full when it succeeded or carries a SOAP fault, but
/// for a streamed one's body, which comes with its connection.
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    /// Whether the body was read to its end, which readies the connection
    /// for the next request.
    read: bool,
    /// The body of a successful streamed answer, still to be read. Boxed,
    /// with its connection, as few answers have them.
    stream: Option<Box<Incoming>>,
    /// The connection a streamed body comes on, kept until it's read.
    connection: Option<Box<Connection>>,
}

impl Answer {
    /// An answer told by its status and headers, whose body, often a whole
    /// web page, stays unread, so its connection closes.
    fn unread(response: Response<Incoming>) -> Self {
        let (head, _) = response.into_parts();
        Self::told(head.status, head.headers)
    }

    /// An answer of `status` and `headers` whose body isn't read.
    fn told(status: StatusCode, headers: HeaderMap) -> Self {
        Self {
            status,
            headers,
            body: Vec::new(),
            read: false,
            stream: None,
            connection: None,
        }
    }
}

/// The body of a successful answer as the server sends it, on a connection
/// of its own ([`Client::stream`]).
pub(crate) struct Streamed {
    /// Kept open until the body ends or is let go.
    _connection: Connection,
    body: Incoming,
    /// The server, for errors.
    authority: String,
}

impl Streamed {
    /// The next part of the body, or `None` once it ended. Fails when the
    /// connection breaks, or when nothing came for `quiet`.
    pub(crate) async fn next(&mut self, quiet: Duration) -> Result<Option<Bytes>> {
        use http_body_util::BodyExt as _;
        loop {
            let frame = tokio::time::timeout(quiet, self.body.frame())
                .await
                .map_err(|_| {
                    CoreError::Network(format!(
                        "{} sent nothing for {}s",
                        self.authority,
                        quiet.as_secs()
                    ))
                })?;
            match frame {
                None => return Ok(None),
                // Trailers, and empty parts, tell nothing.
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data()
                        && !data.is_empty()
                    {
                        return Ok(Some(data));
                    }
                }
                Some(Err(error)) => {
                    return Err(CoreError::Network(format!(
                        "{} broke off its answer: {error}",
                        self.authority
                    )));
                }
            }
        }
    }
}

/// Routes a client's requests to the Mailbox server that keeps the queue of
/// its mailbox's events, as notifications need on Exchange 2013 and later:
/// the mailbox's address in `X-AnchorMailbox` and `X-PreferServerAffinity`
/// on each request, and the `X-BackEndOverrideCookie` a subscription's
/// answer sets on those that follow ("Maintain affinity between a group of
/// subscriptions and the Mailbox server in Exchange").
struct Affinity {
    anchor: HeaderValue,
    /// The cookie, as `name=value`, once an answer set it.
    cookie: Mutex<Option<HeaderValue>>,
}

/// The cookie that names the Mailbox server a subscription is on.
const AFFINITY_COOKIE: &str = "X-BackEndOverrideCookie";

impl Affinity {
    /// Keeps the cookie `headers` set, if they set it.
    fn remember(&self, headers: &HeaderMap) {
        let set = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .filter_map(|value| value.split(';').next())
            .map(str::trim)
            .find(|pair| {
                pair.split_once('=').is_some_and(|(name, value)| {
                    name.trim().eq_ignore_ascii_case(AFFINITY_COOKIE) && !value.is_empty()
                })
            })
            .and_then(|pair| HeaderValue::from_str(pair).ok());
        if let Some(mut cookie) = set {
            cookie.set_sensitive(true);
            *lock(&self.cookie) = Some(cookie);
        }
    }
}

/// What became of a request on one connection.
enum Outcome {
    Answered(Answer),
    /// The connection had closed before a request went out.
    Closed,
    /// The connection is done with, as after a sign-in the server turned
    /// down, and the request starts over on a new one.
    Restart,
}

impl Client {
    pub fn new(endpoint: &Endpoint, credentials: Credentials) -> Result<Self> {
        Self::of(Service::Ews, endpoint, SignIn::Password(credentials))
    }

    /// A client that signs in with the OAuth access tokens `tokens` hands
    /// out.
    pub fn with_tokens(endpoint: &Endpoint, tokens: Arc<dyn Tokens>) -> Result<Self> {
        Self::of(Service::Ews, endpoint, SignIn::Token(tokens))
    }

    /// A client that signs in as `principal`, with the Kerberos sign-in the
    /// computer holds for it.
    pub fn with_device_sign_in(endpoint: &Endpoint, principal: &str) -> Result<Self> {
        Self::of(
            Service::Ews,
            endpoint,
            SignIn::Device(device::Device::new(principal)),
        )
    }

    /// [`Client::with_device_sign_in`], asking `device`'s stand-in for the
    /// computer's Kerberos.
    #[cfg(test)]
    fn with_device(endpoint: &Endpoint, device: device::Device) -> Result<Self> {
        Self::of(Service::Ews, endpoint, SignIn::Device(device))
    }

    /// A client of the Autodiscover service at `endpoint`.
    fn autodiscover(endpoint: &Endpoint, credentials: Credentials) -> Result<Self> {
        Self::of(
            Service::Autodiscover,
            endpoint,
            SignIn::Password(credentials),
        )
    }

    fn of(service: Service, endpoint: &Endpoint, sign_in: SignIn) -> Result<Self> {
        Ok(Self {
            server: Server::new(endpoint)?,
            service,
            connector: net::tls::http1_connector(&endpoint.trusted_certificate_pem)?,
            access: sign_in,
            idle: Mutex::new(Vec::new()),
            scheme: Mutex::new(None),
            fallback: Mutex::new(None),
            affinity: None,
        })
    }

    /// This client with its requests routed to the Mailbox server of the
    /// mailbox at `address`, as notifications need (see [`Affinity`]).
    pub(crate) fn with_affinity(mut self, address: &str) -> Result<Self> {
        let anchor = HeaderValue::from_str(address.trim()).map_err(|_| {
            CoreError::Exchange(format!("{address} can't name a mailbox in a request"))
        })?;
        self.affinity = Some(Affinity {
            anchor,
            cookie: Mutex::new(None),
        });
        Ok(self)
    }

    /// Forgets the Mailbox server an earlier subscription was on, so the
    /// next request goes to the one that has the mailbox now.
    pub(crate) fn forget_affinity(&self) {
        if let Some(affinity) = &self.affinity {
            *lock(&affinity.cookie) = None;
        }
    }

    /// Run an EWS operation, given as the element of the SOAP body, such
    /// as `<m:GetFolder>…</m:GetFolder>`, and return the answer's envelope
    /// of at most `max_bytes`.
    pub async fn call(&self, operation: &str, max_bytes: usize) -> Result<String> {
        let envelope = Bytes::from(soap::envelope(operation));
        let answer = self.post(&envelope, Read::Whole(max_bytes), None).await?;
        crate::sync::progress::moved();
        self.checked(answer)
    }

    /// Run an operation whose answer the server sends in parts over a long
    /// time, as GetStreamingEvents, on a connection of its own, and return
    /// the body as it comes. An answer that failed is the error it reports.
    pub(crate) async fn stream(&self, operation: &str) -> Result<Streamed> {
        let envelope = Bytes::from(soap::envelope(operation));
        let mut answer = self.post(&envelope, Read::Stream, None).await?;
        match (answer.stream.take(), answer.connection.take()) {
            (Some(body), Some(connection)) => Ok(Streamed {
                _connection: *connection,
                body: *body,
                authority: self.server.authority.clone(),
            }),
            // A failure, or a success without a body to stream.
            _ => Err(match self.checked(answer) {
                Ok(_) => self.not_exchange(),
                Err(error) => error,
            }),
        }
    }

    /// Run an operation that mustn't run twice, such as a send. `before`
    /// saves that the request may reach the server from here on, and runs
    /// each time before any of the request goes out, which waits for it.
    /// A failure once the request may have reached the server is
    /// [`CoreError::SendUncertain`], as nothing here can tell whether the
    /// server ran it.
    pub(crate) async fn call_once(
        &self,
        operation: &str,
        max_bytes: usize,
        before: BeforeSend<'_>,
    ) -> Result<String> {
        let envelope = Bytes::from(soap::envelope(operation));
        let answer = self
            .post(&envelope, Read::Whole(max_bytes), Some(before))
            .await?;
        // EWS answers a request it turned down with a SOAP fault, or with
        // a status of its own before reading it. Any other failure, as from
        // a proxy that gave up waiting for the server, may come after the
        // server ran it.
        let status = answer.status;
        let fault = status == StatusCode::INTERNAL_SERVER_ERROR
            && std::str::from_utf8(&answer.body)
                .ok()
                .and_then(soap::fault)
                .is_some();
        if status.is_server_error() && !fault {
            return Err(self.uncertain(&format!("it answered {status}")));
        }
        self.checked(answer)
    }

    /// Check that the server takes the user name and password and has a
    /// mailbox for them, by asking for the inbox.
    pub async fn check_sign_in(&self) -> Result<()> {
        let answer = self.call(soap::GET_INBOX, SIGN_IN_ANSWER_LIMIT).await?;
        match soap::first_response(&answer) {
            Some(Ok(())) => Ok(()),
            Some(Err(problem)) => Err(problem.into_error(&self.server.authority)),
            None => Err(self.not_exchange()),
        }
    }

    /// Check that the sign-in opens the mailbox of `address`, by asking for
    /// its inbox by that address. A sign-in from the organization's sign-in
    /// page names no address, and one of someone else's can't open it.
    pub async fn check_mailbox(&self, address: &str) -> Result<()> {
        let answer = self
            .call(&soap::get_inbox_of(address), SIGN_IN_ANSWER_LIMIT)
            .await?;
        match soap::first_response(&answer) {
            Some(Ok(())) => Ok(()),
            Some(Err(problem)) => Err(match problem.into_error(&self.server.authority) {
                CoreError::Exchange(detail) => CoreError::Auth(format!(
                    "this sign-in can't open the mailbox of {address}, so sign in as its owner ({detail})"
                )),
                error => error,
            }),
            None => Err(self.not_exchange()),
        }
    }

    /// The ways of signing in the server offers to a request that asks for
    /// OAuth with an empty Bearer header, as [MS-XOAUTH] has clients find
    /// the page users sign in at.
    ///
    /// [MS-XOAUTH]: https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-xoauth/
    async fn oauth_challenges(&self) -> Result<Vec<auth::Challenge>> {
        let mut connection = match self.take_idle() {
            Some(connection) => connection,
            None => Connection::open(&self.server, &self.connector).await?,
        };
        let Sent::Answered(response) = connection.send(self.request(None, Some("Bearer"))).await?
        else {
            return Err(CoreError::Network(format!(
                "{} closed the connection before answering",
                self.server.authority
            )));
        };
        let offered = self.challenges(response).await?;
        self.keep(connection);
        Ok(offered)
    }

    /// POST `envelope` and read the answer, signing in as the server asks.
    /// `once` is set for a request that mustn't run twice (see
    /// [`Client::call_once`]).
    async fn post(
        &self,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Answer> {
        let mut opened = 0;
        let mut connection = match self.take_idle() {
            Some(connection) => connection,
            None => {
                opened += 1;
                Connection::open(&self.server, &self.connector).await?
            }
        };
        loop {
            match self.exchange(&mut connection, envelope, read, once).await? {
                Outcome::Answered(mut answer) => {
                    if answer.read {
                        self.keep(connection);
                    } else if answer.stream.is_some() {
                        answer.connection = Some(Box::new(connection));
                    }
                    return Ok(answer);
                }
                Outcome::Closed | Outcome::Restart if opened < MAX_NEW_CONNECTIONS => {
                    opened += 1;
                    connection = Connection::open(&self.server, &self.connector).await?;
                }
                Outcome::Closed | Outcome::Restart => {
                    return Err(CoreError::Network(format!(
                        "{} closed the connection before answering",
                        self.server.authority
                    )));
                }
            }
        }
    }

    /// Send the request on `connection`, signing in first as the server
    /// asks.
    async fn exchange(
        &self,
        connection: &mut Connection,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Outcome> {
        let credentials = match &self.access {
            SignIn::Password(credentials) => credentials,
            SignIn::Token(tokens) => {
                return self
                    .with_token(connection, tokens.as_ref(), envelope, read, once)
                    .await;
            }
            SignIn::Device(device) => {
                return self
                    .send_with_device(connection, device, envelope, read, once)
                    .await;
            }
        };
        loop {
            let scheme = *lock(&self.scheme);
            let Some(scheme) = scheme else {
                // The first request asks how to sign in, without credentials
                // and without the body.
                let Sent::Answered(response) = connection.send(self.request(None, None)).await?
                else {
                    return Ok(Outcome::Closed);
                };
                if self.service == Service::Autodiscover
                    && response.status() != StatusCode::UNAUTHORIZED
                {
                    // A redirect, or no Autodiscover service there.
                    return Ok(Outcome::Answered(Answer::unread(response)));
                }
                let offered = self.challenges(response).await?;
                self.adopt(&offered)
                    .ok_or_else(|| self.unsupported(&offered))?;
                continue;
            };
            return match scheme {
                Scheme::Basic => {
                    let basic = format!(
                        "Basic {}",
                        BASE64.encode(format!("{}:{}", credentials.user, credentials.password))
                    );
                    let request = self.request(Some(envelope), Some(&basic));
                    let Sent::Answered(response) =
                        self.send_body(connection, request, once).await?
                    else {
                        return Ok(Outcome::Closed);
                    };
                    self.answer_once(response, read, once)
                        .await
                        .map(Outcome::Answered)
                }
                Scheme::Kerberos | Scheme::Ntlm | Scheme::Negotiate if connection.signed_in => {
                    match self
                        .send_signed_in(connection, envelope, read, once)
                        .await?
                    {
                        Some(outcome) => Ok(outcome),
                        None => continue,
                    }
                }
                Scheme::Kerberos => {
                    match self
                        .sign_in_kerberos(connection, credentials, envelope, read, once)
                        .await?
                    {
                        Kerberos::Done(outcome) => Ok(outcome),
                        // The next way of signing in goes on this
                        // connection, which saw nothing of Kerberos.
                        Kerberos::Fallback { sent: false } => continue,
                        // Once a ticket went out the server may hold the
                        // connection to it, so a new one signs in afresh.
                        Kerberos::Fallback { sent: true } => Ok(Outcome::Restart),
                    }
                }
                Scheme::Ntlm | Scheme::Negotiate => {
                    self.sign_in(connection, scheme, credentials, envelope, read, once)
                        .await
                }
            };
        }
    }

    /// Send the request on `connection`, which is signed in already. `None`
    /// when the server wants it signed in again, as IIS does when it signs
    /// in each request: a 401 means it didn't run the request.
    async fn send_signed_in(
        &self,
        connection: &mut Connection,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Option<Outcome>> {
        let request = self.request(Some(envelope), None);
        let Sent::Answered(response) = self.send_body(connection, request, once).await? else {
            return Ok(Some(Outcome::Closed));
        };
        if response.status() == StatusCode::UNAUTHORIZED {
            read_challenge_body(response).await?;
            connection.signed_in = false;
            return Ok(None);
        }
        self.answer_once(response, read, once)
            .await
            .map(|answer| Some(Outcome::Answered(answer)))
    }

    /// Send the request on `connection` with an access token. A token the
    /// server turns down, which it may before the token's time is up, is
    /// renewed once: a 401 means the server didn't run the request.
    async fn with_token(
        &self,
        connection: &mut Connection,
        tokens: &dyn Tokens,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Outcome> {
        let mut rejected = None;
        loop {
            let token = tokens.access_token(rejected.as_deref()).await?;
            // It goes in a header as it is (RFC 6750 2.1).
            if !auth::is_token68(&token) {
                return Err(CoreError::Auth(
                    "the sign-in page's server sent a token that can't be used".into(),
                ));
            }
            let request = self.request(Some(envelope), Some(&format!("Bearer {token}")));
            let Sent::Answered(response) = self.send_body(connection, request, once).await? else {
                return Ok(Outcome::Closed);
            };
            if response.status() == StatusCode::UNAUTHORIZED && rejected.is_none() {
                read_challenge_body(response).await?;
                rejected = Some(token);
                continue;
            }
            return self
                .answer_once(response, read, once)
                .await
                .map(Outcome::Answered);
        }
    }

    /// Sign `connection` in with NTLM and send the request with the last
    /// sign-in message, as in the example of MS-NTHT 4.1.
    async fn sign_in(
        &self,
        connection: &mut Connection,
        scheme: Scheme,
        credentials: &Credentials,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Outcome> {
        let negotiate = ntlm::negotiate();
        let offer = format!("{} {}", scheme.name(), BASE64.encode(&negotiate));
        let Sent::Answered(response) = connection.send(self.request(None, Some(&offer))).await?
        else {
            return Ok(Outcome::Closed);
        };
        let offered = self.challenges(response).await?;
        let token = auth::token(&offered, scheme).ok_or_else(|| {
            CoreError::Exchange(format!(
                "{} turned down NTLM sign-in. Its administrator may have turned NTLM off{}",
                self.server.authority,
                kerberos::failure_note(&credentials.user, &self.server)
            ))
        })?;
        let challenge = BASE64
            .decode(token)
            .map_err(|_| ntlm::NtlmError("it isn't base64"))
            .and_then(|message| ntlm::Challenge::parse(&message))
            .map_err(|error| {
                CoreError::Exchange(format!(
                    "{} sent an NTLM challenge Flectar Mail can't answer: {}",
                    self.server.authority, error.0
                ))
            })?;
        let identity = ntlm::Identity::new(&credentials.user, &credentials.password);
        let binding = ntlm::Binding {
            target_name: &self.server.spn,
            channel_bindings: connection.channel_bindings.as_deref(),
        };
        let message = ntlm::authenticate(&negotiate, &challenge, &identity, &binding)
            .map_err(|error| CoreError::Exchange(format!("NTLM sign-in failed: {}", error.0)))?;
        let authenticate = format!("{} {}", scheme.name(), BASE64.encode(message));
        let request = self.request(Some(envelope), Some(&authenticate));
        let Sent::Answered(response) = self.send_body(connection, request, once).await? else {
            return Ok(Outcome::Closed);
        };
        let answer = self.answer_once(response, read, once).await?;
        connection.signed_in = true;
        Ok(Outcome::Answered(answer))
    }

    /// Send a request with its body on `connection`. For a request that
    /// mustn't run twice, `once` notes first that it may reach the server,
    /// and a failure once some of it may have is uncertain. One that never
    /// went out can go on another connection.
    async fn send_body(
        &self,
        connection: &mut Connection,
        request: Request<connection::Body>,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Sent> {
        if let Some(before) = once {
            before().await?;
        }
        match connection.send(request).await {
            Err(error) if once.is_some() => Err(self.uncertain(&error.to_string())),
            sent => sent,
        }
    }

    /// [`Client::answer`] for a request with its body: reading the answer
    /// of a request that mustn't run twice fails uncertain, as the server
    /// got the request. A rejected sign-in means it didn't run it.
    async fn answer_once(
        &self,
        response: Response<Incoming>,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Answer> {
        match self.answer(response, read).await {
            Err(error @ CoreError::Auth(_)) => Err(error),
            Err(error) if once.is_some() => Err(self.uncertain(&error.to_string())),
            answer => answer,
        }
    }

    /// The error of a request that mustn't run twice and may have reached
    /// the server, which is never sent again by itself.
    fn uncertain(&self, why: &str) -> CoreError {
        CoreError::SendUncertain(format!(
            "{} may have taken the request, but its answer didn't come ({why})",
            self.server.authority
        ))
    }

    /// The ways of signing in that a 401 answer offers. Any other answer to
    /// a request without credentials means the address isn't one of
    /// Exchange Web Services, which always asks to sign in.
    async fn challenges(&self, response: Response<Incoming>) -> Result<Vec<auth::Challenge>> {
        if response.status() != StatusCode::UNAUTHORIZED {
            let answer = self
                .answer(response, Read::Whole(CHALLENGE_BODY_LIMIT))
                .await?;
            return Err(match self.checked(answer) {
                Ok(_) => self.not_exchange(),
                Err(error) => error,
            });
        }
        let offered = auth::challenges(response.headers());
        read_challenge_body(response).await?;
        Ok(offered)
    }

    /// Read an answer whose request carried credentials. A 401 means the
    /// server turned them down: the next request asks again how to sign
    /// in, in case the server changed, and nothing here tries again, so a
    /// wrong password counts against the account's lockout limit once.
    async fn answer(&self, response: Response<Incoming>, read: Read) -> Result<Answer> {
        let (head, body) = response.into_parts();
        if let Some(affinity) = &self.affinity {
            affinity.remember(&head.headers);
        }
        if head.status == StatusCode::UNAUTHORIZED {
            *lock(&self.scheme) = None;
            return Err(CoreError::Auth(match &self.access {
                SignIn::Password(credentials) => format!(
                    "{} rejected the user name and password for {}{}",
                    self.server.authority,
                    credentials.user,
                    kerberos::failure_note(&credentials.user, &self.server)
                ),
                SignIn::Token(_) => format!("{} turned down the sign-in", self.server.authority),
                SignIn::Device(device) => format!(
                    "{} turned down the Kerberos sign-in for {}",
                    self.server.authority, device.principal
                ),
            }));
        }
        let mut answer = Answer::told(head.status, head.headers);
        if answer.status.is_success() && read == Read::Stream {
            answer.stream = Some(Box::new(body));
            return Ok(answer);
        }
        // Other answers are told by their status and headers, so their
        // bodies, often whole web pages, stay unread and the connection
        // closes.
        if answer.status.is_success() || answer.status == StatusCode::INTERNAL_SERVER_ERROR {
            answer.body = connection::read_body(body, read.limit(), "Exchange answer").await?;
            answer.read = true;
        }
        Ok(answer)
    }

    /// Ask the server how it takes requests, with a request without
    /// credentials or a body, before trusting it with the password. A 401
    /// leaves its way of signing in and its connection to the next
    /// request.
    async fn probe(&self) -> Result<Answer> {
        let mut connection = match self.take_idle() {
            Some(connection) => connection,
            None => Connection::open(&self.server, &self.connector).await?,
        };
        let Sent::Answered(response) = connection.send(self.request(None, None)).await? else {
            return Err(CoreError::Network(format!(
                "{} closed the connection before answering",
                self.server.authority
            )));
        };
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(Answer::unread(response));
        }
        let headers = response.headers().clone();
        read_challenge_body(response).await?;
        self.adopt(&auth::challenges(&headers));
        self.keep(connection);
        Ok(Answer {
            read: true,
            ..Answer::told(StatusCode::UNAUTHORIZED, headers)
        })
    }

    /// Take up the way of signing in the server offers, with Kerberos first
    /// when this client can try it, and the way to fall back on. A device
    /// sign-in has only Kerberos, under Negotiate.
    fn adopt(&self, offered: &[auth::Challenge]) -> Option<Scheme> {
        let (scheme, fallback) = match &self.access {
            SignIn::Device(_) => (
                auth::offered(offered, Scheme::Kerberos.name()).map(|_| Scheme::Kerberos),
                None,
            ),
            _ => (
                auth::choose(offered, self.kerberos_eligible()),
                auth::choose(offered, false),
            ),
        };
        *lock(&self.fallback) = fallback;
        *lock(&self.scheme) = scheme;
        scheme
    }

    /// The envelope of a successful answer, or what went wrong.
    fn checked(&self, answer: Answer) -> Result<String> {
        let authority = &self.server.authority;
        let status = answer.status;
        if status.is_success() {
            return String::from_utf8(answer.body).map_err(|_| self.not_exchange());
        }
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            // EWS answers a failed request with a SOAP fault and status 500.
            if let Some(problem) = std::str::from_utf8(&answer.body).ok().and_then(soap::fault) {
                return Err(problem.into_error(authority));
            }
        }
        let retry_after = net::retry_after::of(&answer.headers);
        Err(match status {
            StatusCode::TOO_MANY_REQUESTS => CoreError::RateLimited {
                service: authority.clone(),
                kind: LimitKind::Requests,
                retry_after,
                detail: status.to_string(),
            },
            StatusCode::SERVICE_UNAVAILABLE if retry_after.is_some() => CoreError::RateLimited {
                service: authority.clone(),
                kind: LimitKind::Requests,
                retry_after,
                detail: status.to_string(),
            },
            // A 500 without a fault isn't from EWS either.
            status if status.is_server_error() => {
                CoreError::Network(format!("{authority}{UNAVAILABLE}{status})"))
            }
            StatusCode::NOT_FOUND => CoreError::Exchange(format!(
                "{authority} has no Exchange Web Services at {} ({status})",
                self.server.target
            )),
            StatusCode::FORBIDDEN => CoreError::Exchange(format!(
                "{authority} refused access to Exchange Web Services ({status}). Its administrator may have turned them off for this mailbox or for apps like this one"
            )),
            status if status.is_redirection() => {
                let location = answer
                    .headers
                    .get(header::LOCATION)
                    .and_then(|location| location.to_str().ok())
                    .unwrap_or("another address");
                CoreError::Exchange(format!(
                    "{authority} sent the request on to {location} ({status}), which Flectar Mail doesn't follow. Check the server address"
                ))
            }
            status => CoreError::Exchange(format!("{authority} answered {status}")),
        })
    }

    /// A POST to the endpoint, with `body` or none.
    fn request(
        &self,
        body: Option<&Bytes>,
        authorization: Option<&str>,
    ) -> Request<connection::Body> {
        let body = body.cloned().unwrap_or_default();
        let length = body.len();
        let mut request = Request::new(Full::new(body));
        *request.method_mut() = Method::POST;
        *request.uri_mut() = self.server.target.clone();
        let headers = request.headers_mut();
        headers.insert(
            header::HOST,
            HeaderValue::from_str(&self.server.authority).expect("a URL's host is a valid header"),
        );
        headers.insert(
            header::USER_AGENT,
            HeaderValue::from_static(net::proxy::USER_AGENT),
        );
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/xml; charset=utf-8"),
        );
        headers.insert(header::ACCEPT, HeaderValue::from_static("text/xml"));
        // A POST states its length even when it's empty (RFC 9110 8.6),
        // which hyper leaves out for an empty body.
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        if let Some(authorization) = authorization {
            let mut value = HeaderValue::from_str(authorization)
                .expect("a scheme and base64 make a valid header");
            value.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, value);
        }
        if let Some(affinity) = &self.affinity {
            headers.insert("x-anchormailbox", affinity.anchor.clone());
            headers.insert("x-preferserveraffinity", HeaderValue::from_static("true"));
            if let Some(cookie) = lock(&affinity.cookie).clone() {
                headers.insert(header::COOKIE, cookie);
            }
        }
        request
    }

    fn take_idle(&self) -> Option<Connection> {
        let mut idle = lock(&self.idle);
        while let Some((connection, since)) = idle.pop() {
            if since.elapsed() < MAX_IDLE && connection.is_open() {
                return Some(connection);
            }
        }
        None
    }

    fn keep(&self, connection: Connection) {
        let mut idle = lock(&self.idle);
        if connection.is_open() && idle.len() < MAX_IDLE_CONNECTIONS {
            idle.push((connection, Instant::now()));
        }
    }

    fn unsupported(&self, offered: &[auth::Challenge]) -> CoreError {
        let authority = &self.server.authority;
        if matches!(self.access, SignIn::Device(_)) && !offered.is_empty() {
            return CoreError::Exchange(format!(
                "{} doesn't take Kerberos sign-ins. Connect with your password instead",
                self.server.host
            ));
        }
        if offered.is_empty() {
            return CoreError::Exchange(format!(
                "{authority} refused the request without saying how to sign in"
            ));
        }
        // A server that takes only sign-ins at AD FS takes the account
        // through the organization's sign-in page.
        if auth::offered(offered, "Bearer")
            .and_then(|bearer| bearer.param("authorization_uri"))
            .is_some_and(oauth::is_adfs_page)
        {
            return CoreError::Exchange(format!(
                "{authority} only takes sign-ins through the organization's sign-in page, so sign in through your organization instead of with a password"
            ));
        }
        CoreError::Exchange(format!(
            "{authority} asks for a way of signing in Flectar Mail doesn't support ({})",
            auth::names(offered)
        ))
    }

    fn not_exchange(&self) -> CoreError {
        CoreError::Exchange(format!(
            "{} didn't answer as Exchange Web Services do. Check the server address",
            self.server.authority
        ))
    }
}

/// Read the body of a 401 answer to its end, so the connection can carry
/// the next sign-in message.
async fn read_challenge_body(response: Response<Incoming>) -> Result<()> {
    connection::read_body(
        response.into_body(),
        CHALLENGE_BODY_LIMIT,
        "Exchange sign-in answer",
    )
    .await
    .map(drop)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
