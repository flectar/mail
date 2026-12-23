//! Kerberos sign-in, for Exchange servers that turn NTLM off: a ticket for
//! the server, bought with the account's password from a KDC of its domain,
//! offered under Negotiate (RFC 4559) and bound to the TLS connection as
//! [MS-KILE] 3.2.5.8 has Windows bind it. negotiate-auth writes the
//! messages and checks the answers. This module finds the KDCs, carries the
//! messages to them over TCP, keeps the tickets in memory and signs
//! connections in.
//!
//! Kerberos goes first when the server offers Negotiate, as on Windows.
//! Where it can't work, because no KDC answers, the KDC knows no such
//! account or server, or the server turns the ticket down, NTLM signs in as
//! before, and Kerberos waits a while before it's tried there again. A KDC
//! that rejects the password, or says the account is locked or disabled,
//! ends the sign-in instead: NTLM with the same password would only count
//! against the account's lockout limit a second time.
//!
//! [MS-KILE]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-kile/

use super::auth::{self, Scheme};
use super::connection::{Connection, Sent};
use super::{BeforeSend, Client, Credentials, Outcome, Read, Server, lock, read_challenge_body};
use crate::error::{CoreError, Result};
use crate::net;
use crate::net::proxy::{self, Route};
use hyper::body::Bytes;
use hyper::{HeaderMap, StatusCode};
use negotiate_auth::{
    ChannelBinding, Entropy, Error, Handshake, Identity, KdcMessage, KerberosEntropy, Mechanism,
    ServiceTicket, TicketGrantingTicket, TicketRequest, TicketStep, Tickets,
};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::io;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// How long Kerberos is left alone where it couldn't sign in.
const SKIP_FOR: Duration = Duration::from_secs(10 * 60);

/// How long before a ticket runs out a new one is bought.
const RENEW_BEFORE: Duration = Duration::from_secs(5 * 60);

/// How long a KDC may take to accept a connection, and then to answer.
const KDC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const KDC_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// How many of a realm's KDCs are tried before it counts as unreachable.
const KDCS_TRIED: usize = 3;

/// The largest KDC answer read. A ticket whose authorization data lists
/// many groups stays far below it.
const KDC_ANSWER_LIMIT: usize = 1 << 20;

/// The most messages one ticket request sends: two for the AS exchange,
/// and the TGS exchange with a few referrals across realms.
const KDC_MESSAGES: usize = 12;

/// How many legs a sign-in may take: the ticket, a retry after a clock-skew
/// error ([MS-KILE] 3.2.5.8), and the mechListMIC the server asks for after
/// a retry (RFC 4178 5).
///
/// [MS-KILE]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-kile/
const MAX_LEGS: usize = 3;

/// KDC error codes (RFC 4120 7.5.9) that say more than "not here".
const C_PRINCIPAL_UNKNOWN: i32 = 6;
const CLIENT_REVOKED: i32 = 18;
const KEY_EXPIRED: i32 = 23;
const PREAUTH_FAILED: i32 = 24;

/// The key usage of an AS-REP's encrypted part (RFC 4120 7.5.1), which the
/// password's key opens.
const AS_REP_ENC_PART: u32 = 3;

/// What a Kerberos sign-in came to.
pub(super) enum Kerberos {
    /// The request went with a ticket, and this came of it.
    Done(Outcome),
    /// Kerberos can't sign in here, and the client's next way of signing in
    /// takes over: on this connection when nothing went out on it, and on a
    /// new one when the server saw a ticket.
    Fallback { sent: bool },
}

impl Client {
    /// Sign in with a Kerberos ticket and send the request with it, as RFC
    /// 4559 4.2 has a client do: one round trip when the server takes the
    /// ticket. The server's answer may carry its AP-REP, which proves it's
    /// the server the ticket is for (RFC 4120 3.2.4), and it's checked when
    /// it comes. TLS has proven the server already, so an answer without
    /// one is taken, as .NET takes it.
    ///
    /// The connection stays signed in when the server says so with
    /// `Persistent-Auth: true`. Otherwise each request goes with a ticket,
    /// as curl does after a sign-in that took one round trip, since IIS can
    /// be set to sign in each Kerberos request on its own.
    pub(super) async fn sign_in_kerberos(
        &self,
        connection: &mut Connection,
        credentials: &Credentials,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Kerberos> {
        let ticket = match service_ticket(credentials, &self.server).await {
            Ok(Ticket::Ready(ticket)) => ticket,
            Ok(Ticket::Unavailable(why)) => {
                self.fall_back(credentials, &why);
                return Ok(Kerberos::Fallback { sent: false });
            }
            Err(error) => {
                // As after a 401: the next request asks how to sign in.
                *lock(&self.scheme) = None;
                return Err(error);
            }
        };
        let mut handshake = handshake(ticket, &credentials.user, connection.kerberos_binding);
        let mut authorization = match handshake.initial() {
            Ok(authorization) => authorization,
            Err(error) => {
                self.fall_back(credentials, &error.to_string());
                return Ok(Kerberos::Fallback { sent: false });
            }
        };
        for _ in 0..MAX_LEGS {
            let request = self.request(Some(envelope), Some(&authorization));
            let Sent::Answered(response) = self.send_body(connection, request, once).await? else {
                return Ok(Kerberos::Done(Outcome::Closed));
            };
            let token = negotiate_token(response.headers());
            if response.status() == StatusCode::UNAUTHORIZED {
                // The server didn't run the request. It either asks for
                // another leg or turned the ticket down.
                read_challenge_body(response).await?;
                let refused = match token.as_deref().map(|token| handshake.advance(token)) {
                    Some(Ok(_)) if handshake.mechanism() == Some(Mechanism::Ntlm) => {
                        "the server picked NTLM over the ticket".to_owned()
                    }
                    Some(Ok(next)) => {
                        authorization = next;
                        continue;
                    }
                    Some(Err(error)) => error.to_string(),
                    None => "the server turned the ticket down".to_owned(),
                };
                self.fall_back(credentials, &refused);
                return Ok(Kerberos::Fallback { sent: true });
            }
            if let Some(token) = &token
                && let Err(error) = handshake.finish(Some(token.as_str()))
            {
                return Err(self.unproven(&error, once));
            }
            let persistent = persistent(response.headers());
            let answer = self.answer_once(response, read, once).await?;
            connection.signed_in = persistent;
            return Ok(Kerberos::Done(Outcome::Answered(answer)));
        }
        self.fall_back(
            credentials,
            "the server asked for more legs than a Kerberos sign-in takes",
        );
        Ok(Kerberos::Fallback { sent: true })
    }

    /// Whether this client may try Kerberos, as [`eligible`] decides.
    pub(super) fn kerberos_eligible(&self) -> bool {
        match &self.access {
            super::SignIn::Password(credentials) => eligible(&credentials.user, &self.server),
            super::SignIn::Token(_) | super::SignIn::Device(_) => false,
        }
    }

    /// Leave the sign-in to the way of signing in the server offered
    /// besides Kerberos: from now on for this client, and for a while for
    /// every client of the same server and realm.
    fn fall_back(&self, credentials: &Credentials, why: &str) {
        skip(&credentials.user, &self.server, why);
        let fallback = *lock(&self.fallback);
        *lock(&self.scheme) = fallback;
    }

    /// The error of an answer whose AP-REP didn't check out. The server
    /// took the request, so one that mustn't run twice is uncertain.
    fn unproven(&self, error: &Error, once: Option<BeforeSend<'_>>) -> CoreError {
        let authority = &self.server.authority;
        let why = format!(
            "its Kerberos answer didn't prove it's the server the ticket was for ({error})"
        );
        if once.is_some() {
            CoreError::SendUncertain(format!("{authority} took the request, but {why}"))
        } else {
            CoreError::Exchange(format!("{authority} answered, but {why}"))
        }
    }
}

/// Whether to try Kerberos for `user` on `server`: the user name is a
/// user principal name, whose suffix names a realm to look for a KDC in,
/// the connection goes straight to the server, and Kerberos didn't fail
/// there a short while ago. The KDC's connections go straight to it too,
/// as no proxy carries them, and its DNS questions would name the domain
/// outside a proxy, so with one in the way NTLM signs in through it, as
/// Autodiscover keeps its DNS questions in.
pub(super) fn eligible(user: &str, server: &Server) -> bool {
    realm_hint(user).is_some()
        && matches!(
            proxy::http_route(server.owner, &server.url),
            Some(Route::Direct)
        )
        && !skipped(user, server)
}

/// The realm a user principal name's suffix names, in upper case as Active
/// Directory's realms are. `None` for `DOMAIN\ana`, whose NetBIOS domain
/// isn't a realm, or a bare name.
fn realm_hint(user: &str) -> Option<String> {
    let (name, suffix) = user.trim().rsplit_once('@')?;
    let suffix = suffix.to_ascii_lowercase();
    (!name.is_empty() && !name.contains('\\') && net::dns::is_host_name(&suffix))
        .then(|| suffix.to_ascii_uppercase())
}

/// What a sign-in that failed after Kerberos couldn't sign in to `server`
/// adds to its error: why Kerberos couldn't, which may be what matters, as
/// on a server with NTLM turned off, or for an account its domain keeps
/// from NTLM. Empty when Kerberos didn't fail there lately.
pub(super) fn failure_note(user: &str, server: &Server) -> String {
    why_skipped(user, server)
        .map(|why| format!(", and Kerberos couldn't sign in there ({why})"))
        .unwrap_or_default()
}

/// Servers where Kerberos couldn't sign in lately, by service principal
/// name and the realm of the user name.
static SKIPPED: LazyLock<Mutex<HashMap<(String, String), Skipped>>> =
    LazyLock::new(Default::default);

/// When to try Kerberos again on a server where it couldn't sign in, and
/// why it couldn't.
struct Skipped {
    until: Instant,
    why: String,
}

fn skip_key(user: &str, server: &Server) -> Option<(String, String)> {
    Some((server.spn.to_ascii_lowercase(), realm_hint(user)?))
}

fn skipped(user: &str, server: &Server) -> bool {
    why_skipped(user, server).is_some()
}

/// Why Kerberos couldn't sign in to `server`, while it's left alone there.
fn why_skipped(user: &str, server: &Server) -> Option<String> {
    let key = skip_key(user, server)?;
    let mut skipped = lock(&SKIPPED);
    match skipped.get(&key) {
        Some(entry) if entry.until > Instant::now() => Some(entry.why.clone()),
        Some(_) => {
            skipped.remove(&key);
            None
        }
        None => None,
    }
}

fn skip(user: &str, server: &Server, why: &str) {
    tracing::info!(
        server = %server.authority,
        why,
        "Kerberos can't sign in to this Exchange server for now"
    );
    if let Some(key) = skip_key(user, server) {
        let until = Instant::now() + SKIP_FOR;
        lock(&SKIPPED).insert(
            key,
            Skipped {
                until,
                why: why.to_owned(),
            },
        );
    }
}

/// What came of asking for a ticket.
enum Ticket {
    Ready(ServiceTicket),
    /// Kerberos can't sign in, for this reason, and NTLM may.
    Unavailable(String),
}

/// How a ticket request ended without tickets.
enum Failed {
    /// No KDC of the realm answered.
    Unreachable(String),
    /// The KDC knows no such user, which another realm may.
    UnknownUser(String),
    /// Kerberos can't work here, and NTLM may.
    Unavailable(String),
    /// The KDC turned down the password or the account, which ends the
    /// sign-in.
    Refused(CoreError),
}

/// Tickets bought with passwords, in memory only, by a fingerprint of the
/// user name and password ([`fingerprint`]): an account that signs in with
/// another password never gets them.
static TICKETS: LazyLock<Mutex<HashMap<[u8; 32], Held>>> = LazyLock::new(Default::default);

#[derive(Default)]
struct Held {
    /// The ticket-granting ticket, which buys tickets without the password.
    tgt: Option<TicketGrantingTicket>,
    /// Tickets for servers, by service principal name in lower case.
    services: HashMap<String, ServiceTicket>,
}

/// A ticket for `server` for the user of `credentials`: one held already,
/// one the ticket-granting ticket held buys, or one bought with the
/// password from a KDC of the user's realm.
async fn service_ticket(credentials: &Credentials, server: &Server) -> Result<Ticket> {
    let fingerprint = fingerprint(credentials);
    let spn = server.spn.to_ascii_lowercase();
    let tgt = {
        let held = lock(&TICKETS);
        let held = held.get(&fingerprint);
        if let Some(ticket) = held
            .and_then(|held| held.services.get(&spn))
            .filter(|ticket| fresh(ticket.expires()))
        {
            return Ok(Ticket::Ready(ticket.clone()));
        }
        held.and_then(|held| held.tgt.clone())
            .filter(|tgt| fresh(tgt.expires()))
    };
    if let Some(tgt) = tgt {
        let tickets = match TicketRequest::with_tgt(&tgt, &server.spn, &entropy()) {
            Ok((request, message)) => run(request, message, &credentials.user).await,
            Err(error) => return Ok(Ticket::Unavailable(error.to_string())),
        };
        let failed = match tickets {
            Ok(tickets) => return Ok(Ticket::Ready(keep(fingerprint, &spn, tickets, false))),
            Err(failed) => failed,
        };
        // The next sign-in starts again from the password.
        if let Some(held) = lock(&TICKETS).get_mut(&fingerprint) {
            held.tgt = None;
        }
        return match failed {
            Failed::Refused(error) => Err(error),
            Failed::Unreachable(why) | Failed::UnknownUser(why) | Failed::Unavailable(why) => {
                Ok(Ticket::Unavailable(why))
            }
        };
    }
    let realms = realms(&credentials.user, &server.host);
    let mut why = None;
    for realm in &realms {
        let identity =
            Identity::new(&credentials.user, credentials.password.clone()).realm(realm.clone());
        let tickets = match TicketRequest::new(&identity, &server.spn, &entropy()) {
            Ok((request, message)) => run(request, message, &credentials.user).await,
            Err(error) => return Ok(Ticket::Unavailable(error.to_string())),
        };
        match tickets {
            Ok(tickets) => return Ok(Ticket::Ready(keep(fingerprint, &spn, tickets, true))),
            Err(Failed::Refused(error)) => return Err(error),
            Err(Failed::Unavailable(reason)) => return Ok(Ticket::Unavailable(reason)),
            // Another realm may have the user, or KDCs that answer.
            Err(Failed::Unreachable(reason) | Failed::UnknownUser(reason)) => {
                why = Some(reason);
            }
        }
    }
    Ok(Ticket::Unavailable(why.unwrap_or_else(|| {
        format!("no KDC found for {}", realms.join(" or "))
    })))
}

/// Keep the tickets a request bought, and give back the one for the
/// server. `tgt` is whether to keep its ticket-granting ticket, which only
/// the password's AS exchange gets.
fn keep(fingerprint: [u8; 32], spn: &str, tickets: Tickets, tgt: bool) -> ServiceTicket {
    let (service, granting) = tickets.into_parts();
    let mut held = lock(&TICKETS);
    held.retain(|_, held| {
        held.services.retain(|_, ticket| fresh(ticket.expires()));
        held.tgt = held.tgt.take().filter(|tgt| fresh(tgt.expires()));
        held.tgt.is_some() || !held.services.is_empty()
    });
    let held = held.entry(fingerprint).or_default();
    if tgt {
        held.tgt = Some(granting);
    }
    held.services.insert(spn.to_owned(), service.clone());
    service
}

/// A key for the tickets of a user name and password that holds neither:
/// their SHA-256 under a key made up for each run of the app.
fn fingerprint(credentials: &Credentials) -> [u8; 32] {
    static KEY: LazyLock<[u8; 32]> = LazyLock::new(rand::random);
    let mut hash = Sha256::new();
    hash.update(*KEY);
    hash.update(credentials.user.as_bytes());
    hash.update([0]);
    hash.update(credentials.password.as_bytes());
    hash.finalize().into()
}

/// Whether a ticket that runs out at `expires` still has a while to go.
fn fresh(expires: Duration) -> bool {
    expires > now() + RENEW_BEFORE
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// The time and randomness one Kerberos message takes.
fn entropy() -> KerberosEntropy {
    KerberosEntropy::new(rand::random(), now())
}

/// Carry a ticket request through the KDCs of the realms its messages go
/// to, until it ends.
async fn run(
    mut request: TicketRequest,
    mut message: KdcMessage,
    user: &str,
) -> std::result::Result<Tickets, Failed> {
    let mut found: HashMap<String, Vec<Kdc>> = HashMap::new();
    for _ in 0..KDC_MESSAGES {
        let realm = message.realm().to_owned();
        if !found.contains_key(&realm) {
            let kdcs = kdcs(&realm).await;
            found.insert(realm.clone(), kdcs);
        }
        let kdcs = found.get(&realm).map(Vec::as_slice).unwrap_or_default();
        if kdcs.is_empty() {
            return Err(Failed::Unreachable(format!("no KDC found for {realm}")));
        }
        let Some(reply) = ask(kdcs, message.bytes()).await else {
            return Err(Failed::Unreachable(format!("no KDC of {realm} answered")));
        };
        match request.receive(&reply, &entropy()) {
            Ok(TicketStep::Send(next)) => message = next,
            Ok(TicketStep::Done(tickets)) => return Ok(tickets),
            Ok(_) => return Err(Failed::Unavailable("an unknown step".into())),
            Err(error) => return Err(failed(error, user)),
        }
    }
    Err(Failed::Unavailable(
        "the KDCs asked for more messages than a ticket takes".into(),
    ))
}

/// What a KDC's refusal means for the sign-in.
fn failed(error: Error, user: &str) -> Failed {
    match &error {
        Error::KdcRefused {
            code: C_PRINCIPAL_UNKNOWN,
            ..
        } => Failed::UnknownUser(error.to_string()),
        Error::KdcRefused {
            realm,
            code: PREAUTH_FAILED,
            ..
        } => Failed::Refused(rejected_password(realm, user)),
        Error::KdcRefused {
            realm,
            code: CLIENT_REVOKED,
            ..
        } => Failed::Refused(CoreError::Auth(format!(
            "the domain {realm} turned down {user}: the account is disabled, locked out or expired, or can't sign in at this hour"
        ))),
        Error::KdcRefused {
            code: KEY_EXPIRED, ..
        } => Failed::Refused(CoreError::Auth(format!(
            "the password of {user} has expired. Change it, then sign in again"
        ))),
        // An answer the password's key doesn't open, from a KDC that
        // doesn't ask the account to prove its password first.
        Error::Crypto {
            usage: Some(AS_REP_ENC_PART),
            ..
        } => Failed::Refused(CoreError::Auth(format!(
            "the domain rejected the password for {user}"
        ))),
        _ => Failed::Unavailable(error.to_string()),
    }
}

fn rejected_password(realm: &str, user: &str) -> CoreError {
    CoreError::Auth(format!(
        "the domain {realm} rejected the password for {user}"
    ))
}

/// The realms to look for the user's KDC in, in order: the one a user
/// principal name's suffix names, which RFC 6806 7 lets a client guess
/// first, then the domains above the server's name up to its registrable
/// domain. Active Directory lets a user principal name end in any domain
/// the organization has, such as its mail domain, while the directory's
/// own domain is often the one the server is in. Either KDC finds the user
/// by the whole name.
fn realms(user: &str, host: &str) -> Vec<String> {
    let mut realms: Vec<String> = realm_hint(user).into_iter().collect();
    let host = host.to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() {
        return realms;
    }
    if let Some(registrable) = psl::domain_str(&host) {
        let mut domain = host.as_str();
        while let Some((_, parent)) = domain.split_once('.') {
            if parent.len() < registrable.len() {
                break;
            }
            let realm = parent.to_ascii_uppercase();
            if !realms.contains(&realm) {
                realms.push(realm);
            }
            domain = parent;
        }
    }
    realms
}

/// A KDC, which takes Kerberos over TCP.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kdc {
    host: String,
    port: u16,
}

/// The KDCs of `realm` in the order to try them, from its SRV records
/// (RFC 4120 7.2.3.2, [MS-KILE] 3.2.3).
///
/// [MS-KILE]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-kile/
async fn kdcs(realm: &str) -> Vec<Kdc> {
    #[cfg(test)]
    {
        let started: Vec<Kdc> = lock(&TEST_KDCS)
            .iter()
            .filter(|(known, _)| known.eq_ignore_ascii_case(realm))
            .map(|(_, port)| Kdc {
                host: "127.0.0.1".into(),
                port: *port,
            })
            .collect();
        if !started.is_empty() || !KDCS_FROM_DNS.load(std::sync::atomic::Ordering::SeqCst) {
            return started;
        }
    }
    net::dns::services_in_order("_kerberos._tcp", realm)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|service| Kdc {
            host: service.target,
            port: service.port,
        })
        .collect()
}

/// KDCs that tests start on loopback, by realm, in place of DNS.
#[cfg(test)]
pub(super) static TEST_KDCS: Mutex<Vec<(String, u16)>> = Mutex::new(Vec::new());

/// Whether DNS finds the KDCs of the realms no test started one for, as
/// the live test has it. Never in the other tests, which don't ask DNS.
#[cfg(test)]
pub(super) static KDCS_FROM_DNS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Send `message` to the first of `kdcs` that takes it and read the answer.
/// `None` when none of them answered.
async fn ask(kdcs: &[Kdc], message: &[u8]) -> Option<Vec<u8>> {
    for kdc in kdcs.iter().take(KDCS_TRIED) {
        match ask_one(kdc, message).await {
            Ok(reply) => return Some(reply),
            Err(error) => tracing::debug!(%error, kdc = %kdc.host, "KDC didn't answer"),
        }
    }
    None
}

/// One KDC message over TCP, with its length first in four bytes, as
/// RFC 4120 7.2.2 frames it, and the answer framed the same way.
async fn ask_one(kdc: &Kdc, message: &[u8]) -> io::Result<Vec<u8>> {
    let timed_out =
        |what: &str| io::Error::new(io::ErrorKind::TimedOut, format!("{what} timed out"));
    let connect = net::timeouts::scaled(KDC_CONNECT_TIMEOUT);
    let mut stream = tokio::time::timeout(connect, net::connect_tcp(&kdc.host, kdc.port))
        .await
        .map_err(|_| timed_out("connecting"))??;
    let length = u32::try_from(message.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "message too long"))?;
    let answer = net::timeouts::scaled(KDC_ANSWER_TIMEOUT);
    tokio::time::timeout(answer, async {
        let mut framed = length.to_be_bytes().to_vec();
        framed.extend_from_slice(message);
        stream.write_all(&framed).await?;
        let mut length = [0; 4];
        stream.read_exact(&mut length).await?;
        // The top bit is reserved for longer lengths, which no KDC sends.
        let length = usize::try_from(u32::from_be_bytes(length)).unwrap_or(usize::MAX);
        if length > KDC_ANSWER_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the answer is too long",
            ));
        }
        let mut reply = vec![0; length];
        stream.read_exact(&mut reply).await?;
        Ok(reply)
    })
    .await
    .map_err(|_| timed_out("the answer"))?
}

/// A Negotiate handshake that offers `ticket` first and NTLM behind it, as
/// Windows does, bound to the connection's TLS channel. NTLM's half never
/// runs: when the server picks NTLM, this client's own NTLM signs in on a
/// new connection, so the handshake gets no password.
fn handshake(ticket: ServiceTicket, user: &str, binding: ChannelBinding) -> Handshake {
    Handshake::kerberos(
        ticket,
        Identity::new(user, String::new()),
        Entropy::from_unix_time(rand::random(), now()),
        [entropy(), entropy()],
    )
    .channel_binding(binding)
}

/// The Negotiate challenge that carries a token, as the whole header value
/// `Negotiate <token>`.
fn negotiate_token(headers: &HeaderMap) -> Option<String> {
    auth::token(&auth::challenges(headers), Scheme::Negotiate)
        .map(|token| format!("Negotiate {token}"))
}

/// Whether the server says the connection stays signed in, as IIS does
/// with `Persistent-Auth: true`.
pub(super) fn persistent(headers: &HeaderMap) -> bool {
    headers
        .get("persistent-auth")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_principal_name_names_a_realm_and_a_netbios_domain_doesnt() {
        assert_eq!(
            realm_hint("ana@corp.example.test").as_deref(),
            Some("CORP.EXAMPLE.TEST")
        );
        assert_eq!(
            realm_hint(" ana@Example.Test ").as_deref(),
            Some("EXAMPLE.TEST")
        );
        assert_eq!(realm_hint("EXAMPLE\\ana"), None);
        assert_eq!(realm_hint("EXAMPLE\\ana@example.test"), None);
        assert_eq!(realm_hint("ana"), None);
        assert_eq!(realm_hint("@example.test"), None);
        assert_eq!(realm_hint("ana@corp"), None);
    }

    #[test]
    fn realms_follow_the_user_principal_name_then_the_servers_domains() {
        assert_eq!(
            realms("ana@example.test", "mail.corp.example.test"),
            ["EXAMPLE.TEST", "CORP.EXAMPLE.TEST"]
        );
        assert_eq!(
            realms("ana@example.com", "mail.example.com"),
            ["EXAMPLE.COM"]
        );
        // Never a public suffix such as co.uk.
        assert_eq!(
            realms("ana@example.co.uk", "mail.eu.example.co.uk"),
            ["EXAMPLE.CO.UK", "EU.EXAMPLE.CO.UK"]
        );
        assert_eq!(realms("ana@example.com", "10.0.0.5"), ["EXAMPLE.COM"]);
        assert_eq!(realms("ana@example.com", "localhost"), ["EXAMPLE.COM"]);
        assert!(realms("EXAMPLE\\ana", "mail.example.com").contains(&"EXAMPLE.COM".to_owned()));
    }

    #[test]
    fn the_server_says_whether_the_connection_stays_signed_in() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("Persistent-Auth", value.parse().unwrap());
            persistent(&headers)
        };
        assert!(with("true"));
        assert!(with(" True "));
        assert!(!with("false"));
        assert!(!persistent(&HeaderMap::new()));
    }

    #[test]
    fn a_fingerprint_changes_with_the_password() {
        let credentials = |password: &str| Credentials {
            user: "ana@example.test".into(),
            password: password.into(),
        };
        assert_eq!(
            fingerprint(&credentials("a")),
            fingerprint(&credentials("a"))
        );
        assert_ne!(
            fingerprint(&credentials("a")),
            fingerprint(&credentials("b"))
        );
    }

    #[test]
    fn refusals_that_end_the_sign_in_say_why() {
        let refused = |code| {
            failed(
                Error::KdcRefused {
                    realm: "CORP.EXAMPLE.TEST".into(),
                    code,
                    status: None,
                },
                "ana@example.test",
            )
        };
        let Failed::Refused(CoreError::Auth(message)) = refused(PREAUTH_FAILED) else {
            panic!("a wrong password ends the sign-in");
        };
        assert_eq!(
            message,
            "the domain CORP.EXAMPLE.TEST rejected the password for ana@example.test"
        );
        assert!(matches!(
            refused(CLIENT_REVOKED),
            Failed::Refused(CoreError::Auth(_))
        ));
        assert!(matches!(
            refused(KEY_EXPIRED),
            Failed::Refused(CoreError::Auth(_))
        ));
        assert!(matches!(
            refused(C_PRINCIPAL_UNKNOWN),
            Failed::UnknownUser(_)
        ));
        // No account holds the server's name, or none has an AES key.
        assert!(matches!(refused(7), Failed::Unavailable(_)));
        assert!(matches!(refused(14), Failed::Unavailable(_)));
    }
}
