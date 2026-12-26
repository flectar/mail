//! Signing in as the person signed in to the computer (#809): with the
//! Kerberos ticket their organization's domain gave them, which the system
//! keeps, so Flectar Mail holds no password. The system's own Kerberos
//! writes and checks the messages: SSPI on Windows, GSS.framework on macOS,
//! and MIT Kerberos's libgssapi_krb5 on Linux, loaded when it's there.
//!
//! Only Kerberos signs in, never NTLM, so nothing derived from the password
//! reaches the server. The ticket is for the server's own name, bound to the
//! TLS connection as Extended Protection checks ([MS-KILE] 3.2.5.8), and
//! never delegated. The server's answer may prove it holds the ticket's key
//! (mutual authentication), and one that tries and fails is turned away.
//! The ticket goes to the account's server alone, since a client follows no
//! redirect. Each sign-in asks the system again, as the principal the
//! account was added as, and never as anyone else the computer later holds
//! a ticket for.
//!
//! [MS-KILE]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-kile/

use super::auth::{self, Scheme};
use super::connection::{Connection, Sent};
use super::{BeforeSend, Client, Outcome, Read, kerberos, lock, read_challenge_body};
use crate::error::{CoreError, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hyper::body::Bytes;
use hyper::{HeaderMap, StatusCode};
use std::fmt;
use std::sync::Arc;

#[cfg(all(device_kerberos, not(windows)))]
mod gss;
#[cfg(all(device_kerberos, windows))]
mod sspi;

#[cfg(all(device_kerberos, not(windows)))]
use gss as system;
#[cfg(all(device_kerberos, windows))]
use sspi as system;

/// How many requests a sign-in may take: the ticket, and a leg or two
/// more when the server asks, as for a mechListMIC (RFC 4178 5).
const MAX_LEGS: usize = 3;

/// Where the application data of a connection's channel bindings starts in
/// the bindings NTLM takes ([`Connection::channel_bindings`]): after the
/// address types and lengths, which are zero, and the data's length.
const APPLICATION_DATA: usize = 20;

/// The account this computer holds a Kerberos sign-in for, such as
/// `ana@CORP.EXAMPLE.COM`, which an Exchange account can sign in as. `None`
/// when it holds none that works, and on devices that can't sign in this
/// way. It asks the system, so it blocks for a moment.
pub fn account() -> Option<String> {
    #[cfg(device_kerberos)]
    {
        system::account()
    }
    #[cfg(not(device_kerberos))]
    {
        None
    }
}

/// Whether this computer holds a Kerberos sign-in for `principal`, even one
/// whose time ran out, so signing in again here can bring it back. It asks
/// the system, so it blocks for a moment.
pub fn holds(principal: &str) -> bool {
    #[cfg(device_kerberos)]
    {
        !principal.trim().is_empty() && system::holds(principal.trim())
    }
    #[cfg(not(device_kerberos))]
    {
        let _ = principal;
        false
    }
}

/// How a client signs in as the computer's Kerberos sign-in.
#[derive(Clone)]
pub(super) struct Device {
    /// The principal the account was added as.
    pub(super) principal: String,
    system: Arc<dyn System>,
}

impl Device {
    pub(super) fn new(principal: &str) -> Self {
        Self {
            principal: principal.trim().to_owned(),
            system: Arc::new(Platform),
        }
    }

    /// One that asks `system` in place of the computer's Kerberos, for
    /// tests.
    #[cfg(test)]
    pub(super) fn with_system(principal: &str, system: Arc<dyn System>) -> Self {
        Self {
            principal: principal.to_owned(),
            system,
        }
    }
}

/// The computer's Kerberos, which starts sign-ins.
pub(super) trait System: Send + Sync {
    /// Start a sign-in as `principal` to the server `host`, bound to the
    /// connection's channel by `application_data`, the bindings' data
    /// (RFC 5056 2.1), when the connection has bindings.
    fn begin(
        &self,
        principal: &str,
        host: &str,
        application_data: Option<&[u8]>,
    ) -> std::result::Result<Box<dyn Handshake>, Failure>;
}

/// One sign-in's messages, as the system writes and checks them.
pub(super) trait Handshake: Send {
    /// The next token for the server: the first, with `None`, or the one
    /// that answers the server's `token`. `None` when the handshake has
    /// nothing more to send.
    fn step(&mut self, token: Option<&[u8]>) -> std::result::Result<Option<Vec<u8>>, Failure>;

    /// Whether the handshake finished, with the server proven to hold the
    /// ticket's key.
    fn proven(&self) -> bool;
}

/// Why the system couldn't sign in. Devices without Kerberos only ever have
/// no ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(device_kerberos, test)), allow(dead_code))]
pub(super) enum Failure {
    /// The computer holds no Kerberos sign-in for the principal.
    NoTicket,
    /// Its sign-in ran out, or the domain no longer takes it.
    Expired,
    /// No domain controller of its realm answered.
    Unreachable,
    /// The domain knows no service by the server's name.
    UnknownServer,
    /// Anything else, in the system's words.
    Other(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoTicket => formatter.write_str("no ticket for the principal"),
            Self::Expired => formatter.write_str("the ticket has expired"),
            Self::Unreachable => formatter.write_str("no domain controller answered"),
            Self::UnknownServer => formatter.write_str("the domain knows no such server"),
            Self::Other(why) => formatter.write_str(why),
        }
    }
}

/// The computer's own Kerberos.
struct Platform;

impl System for Platform {
    fn begin(
        &self,
        principal: &str,
        host: &str,
        application_data: Option<&[u8]>,
    ) -> std::result::Result<Box<dyn Handshake>, Failure> {
        #[cfg(device_kerberos)]
        {
            system::begin(principal, host, application_data)
        }
        #[cfg(not(device_kerberos))]
        {
            let _ = (principal, host, application_data);
            Err(Failure::NoTicket)
        }
    }
}

impl Client {
    /// Send the request on `connection`, signing in first with the
    /// computer's Kerberos sign-in. A server that doesn't offer Negotiate
    /// is turned away, since nothing else signs in without a password.
    pub(super) async fn send_with_device(
        &self,
        connection: &mut Connection,
        device: &Device,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Outcome> {
        loop {
            if lock(&self.scheme).is_none() {
                // The first request asks how to sign in, without the body.
                let Sent::Answered(response) = connection.send(self.request(None, None)).await?
                else {
                    return Ok(Outcome::Closed);
                };
                let offered = self.challenges(response).await?;
                self.adopt(&offered)
                    .ok_or_else(|| self.unsupported(&offered))?;
                continue;
            }
            if connection.signed_in {
                match self
                    .send_signed_in(connection, envelope, read, once)
                    .await?
                {
                    Some(outcome) => return Ok(outcome),
                    None => continue,
                }
            }
            return self
                .sign_in_device(connection, device, envelope, read, once)
                .await;
        }
    }

    /// Sign in with a ticket from the computer's Kerberos and send the
    /// request with it, as RFC 4559 4.2 has a client do. The answer may
    /// carry the server's last token, which must prove it holds the
    /// ticket's key. TLS has proven the server already, so an answer
    /// without one is taken, as .NET and the password's Kerberos take it.
    async fn sign_in_device(
        &self,
        connection: &mut Connection,
        device: &Device,
        envelope: &Bytes,
        read: Read,
        once: Option<BeforeSend<'_>>,
    ) -> Result<Outcome> {
        let application_data = connection
            .channel_bindings
            .as_deref()
            .and_then(|bindings| bindings.get(APPLICATION_DATA..))
            .map(<[u8]>::to_vec);
        let system = device.system.clone();
        let principal = device.principal.clone();
        let host = self.server.host.clone();
        let begun = blocking(move || -> std::result::Result<_, Failure> {
            let mut handshake = system.begin(&principal, &host, application_data.as_deref())?;
            let first = handshake.step(None)?;
            Ok((handshake, first))
        })
        .await?;
        let (mut handshake, first) =
            begun.map_err(|failure| self.device_failed(&failure, device))?;
        let Some(mut token) = first else {
            return Err(self.device_failed(
                &Failure::Other("the system's Kerberos had no ticket to send".into()),
                device,
            ));
        };
        for _ in 0..MAX_LEGS {
            let authorization = format!("{} {}", Scheme::Kerberos.name(), BASE64.encode(&token));
            let request = self.request(Some(envelope), Some(&authorization));
            let Sent::Answered(response) = self.send_body(connection, request, once).await? else {
                return Ok(Outcome::Closed);
            };
            let answered = server_token(response.headers());
            if response.status() == StatusCode::UNAUTHORIZED {
                // The server didn't run the request. It either asks for
                // another leg, as for the client's mechListMIC once its
                // own came (RFC 4178 5), or turned the ticket down.
                read_challenge_body(response).await?;
                let Some(Some(answered)) = answered else {
                    return Err(self.device_turned_down(device, None));
                };
                let (back, next) = step(handshake, answered).await?;
                handshake = back;
                match next {
                    Ok(Some(next)) => {
                        token = next;
                        continue;
                    }
                    Ok(None) => return Err(self.device_turned_down(device, None)),
                    Err(failure) => return Err(self.device_turned_down(device, Some(&failure))),
                }
            }
            if !handshake.proven() {
                match answered {
                    // A token that isn't base64 proves nothing.
                    Some(None) => return Err(self.device_unproven(once)),
                    Some(Some(answered)) => {
                        let (back, proof) = step(handshake, answered).await?;
                        if proof.is_err() || !back.proven() {
                            return Err(self.device_unproven(once));
                        }
                    }
                    None => {}
                }
            }
            let persistent = kerberos::persistent(response.headers());
            let answer = self.answer_once(response, read, once).await?;
            connection.signed_in = persistent;
            return Ok(Outcome::Answered(answer));
        }
        Err(self.device_turned_down(device, None))
    }

    /// The error of a sign-in the system couldn't make.
    fn device_failed(&self, failure: &Failure, device: &Device) -> CoreError {
        let host = &self.server.host;
        match failure {
            Failure::NoTicket => CoreError::Auth(format!(
                "This device has no Kerberos sign-in for {}. Sign in with the account's password instead",
                device.principal
            )),
            Failure::Expired => CoreError::Auth(
                "This computer's Kerberos sign-in has expired. Sign in to your organization again on this computer, then try again"
                    .into(),
            ),
            Failure::Unreachable => CoreError::Network(
                "Couldn't reach your organization's domain controller. Connect to its network or VPN, then try again"
                    .into(),
            ),
            Failure::UnknownServer => CoreError::Exchange(format!(
                "Your organization's domain has no Kerberos sign-in for {host}. Connect with your password, or ask its admin to set one up"
            )),
            Failure::Other(why) => CoreError::Auth(format!(
                "This computer's Kerberos couldn't sign in to {host} ({why})"
            )),
        }
    }

    /// The error of a server that turned the ticket down, with why when the
    /// system read it in the server's answer. The next request asks again
    /// how to sign in.
    fn device_turned_down(&self, device: &Device, why: Option<&Failure>) -> CoreError {
        *lock(&self.scheme) = None;
        let why = why.map(|why| format!(" ({why})")).unwrap_or_default();
        CoreError::Auth(format!(
            "{} turned down the Kerberos sign-in for {}{why}",
            self.server.authority, device.principal
        ))
    }

    /// The error of an answer whose last token didn't prove the server
    /// holds the ticket's key. The server took the request, so one that
    /// mustn't run twice is uncertain.
    fn device_unproven(&self, once: Option<BeforeSend<'_>>) -> CoreError {
        let host = &self.server.host;
        if once.is_some() {
            CoreError::SendUncertain(format!(
                "{host} took the request, but couldn't prove it's the server your organization's domain knows"
            ))
        } else {
            CoreError::Exchange(format!(
                "{host} couldn't prove it's the server your organization's domain knows, so Flectar Mail didn't connect"
            ))
        }
    }
}

/// The server's Negotiate token, decoded: `Some(None)` when it isn't
/// base64.
fn server_token(headers: &HeaderMap) -> Option<Option<Vec<u8>>> {
    auth::token(&auth::challenges(headers), Scheme::Kerberos).map(|token| BASE64.decode(token).ok())
}

/// What a handshake said to a token: its next token, if any.
type Next = std::result::Result<Option<Vec<u8>>, Failure>;

/// Answer the server's `token`, off the async threads, since the system
/// may ask a domain controller first. The handshake comes back with what
/// it said.
async fn step(
    mut handshake: Box<dyn Handshake>,
    token: Vec<u8>,
) -> Result<(Box<dyn Handshake>, Next)> {
    blocking(move || {
        let next = handshake.step(Some(&token));
        (handshake, next)
    })
    .await
}

/// Run `work`, which blocks while the system's Kerberos asks a domain
/// controller, off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    crate::tasks::spawn_blocking(work)
        .await
        .map_err(|error| CoreError::Other(format!("Kerberos sign-in stopped: {error}")))
}
