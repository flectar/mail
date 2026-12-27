//! Thin wrapper around async-imap. Everything the sync engine needs goes
//! through `ImapSession`, so async-imap API churn stays contained here.
//!
//! Incremental sync is done with new-UID fetches, windowed flag polls, and
//! UID-set reconciliation, which is correct on every server. Where the server
//! has CONDSTORE (RFC 7162), the mod-sequence that STATUS reports tells which
//! mailboxes need none of that, and which flags changed.

use crate::error::{CoreError, LimitKind, Result};
use crate::mime::{self, MimePlan, PartLocation};
use crate::net::{self, MailStream};
use async_imap::imap_proto::AttributeValue;
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

mod bulk;
mod compress;
pub use bulk::{
    CommandLimits, Moved, Named, store_flag_of_many, uid_copy_many, uid_expunge_many,
    uid_fetch_kept, uid_fetch_message_ids, uid_fetch_newest_message_ids, uid_fetch_sizes,
    uid_move_many, uid_search_among,
};

use compress::ImapStream;

// async-imap with runtime-tokio speaks tokio's AsyncRead/AsyncWrite natively.
pub type Session = async_imap::Session<ImapStream>;

/// Metadata and mutation commands must never be able to wedge a sync actor.
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection from before the network came back has to answer a
/// command that asks the server for nothing.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Background message-content reads are allowed a little longer, but remain
/// bounded so a throttled server cannot pin a worker forever.
pub const CONTENT_TIMEOUT: Duration = Duration::from_secs(60);
/// User-requested attachment reads may be large and get a larger deadline.
pub const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(120);

async fn with_deadline<T, F>(label: &'static str, timeout: Duration, future: F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    // As long as the account's server timeout stretches it (#252).
    let timeout = net::timeouts::scaled(timeout);
    tokio::time::timeout(timeout, future).await.map_err(|_| {
        tracing::warn!(
            operation = label,
            seconds = timeout.as_secs(),
            "imap operation timed out"
        );
        CoreError::Imap(format!("{label} timed out after {}s", timeout.as_secs()))
    })?
}

/// The same with a limit only where there is one.
async fn within<T, F>(label: &'static str, limit: Option<Duration>, future: F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    match limit {
        Some(limit) => with_deadline(label, limit, future).await,
        None => future.await,
    }
}

#[derive(Clone)]
pub enum ImapCredentials {
    Password { user: String, password: String },
    XOAuth2 { user: String, access_token: String },
}

impl ImapCredentials {
    /// The OAuth access token these credentials sign in with.
    pub fn access_token(&self) -> Option<&str> {
        match self {
            Self::Password { .. } => None,
            Self::XOAuth2 { access_token, .. } => Some(access_token),
        }
    }
}

struct XOAuth2Authenticator {
    response: String,
    /// The initial client response is sent exactly once. Any further challenge
    /// is the server's SASL *error* response, which must be answered per RFC.
    sent_initial: bool,
}

/// The server a sign-in goes to, as error messages name it.
#[derive(Clone, Copy)]
struct SignInTarget<'a> {
    host: &'a str,
    port: u16,
    /// Text a server sends over an unencrypted connection could come from
    /// anyone on the path.
    encrypted: bool,
}

/// A server's tagged NO or BAD reply to a command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerReply {
    /// BAD (the command wasn't understood) rather than NO.
    bad: bool,
    /// The response code in upper case: AUTHENTICATIONFAILED, NONEXISTENT
    /// and the other RFC 5530 codes, or one imap-proto parses, such as ALERT
    /// or TRYCREATE (RFC 9051 7.1).
    code: Option<String>,
    /// The server's text.
    text: String,
}

impl ServerReply {
    /// async-imap hands a tagged NO or BAD on only as text (async-imap
    /// 0.12): `code: {code:?}, info: {information:?}` from
    /// `Connection::check_status_ok`, and `outcome: {outcome:?}` from
    /// SELECT, EXAMINE and STATUS (`parse_mailbox`, `parse_status`).
    /// imap-proto parses ALERT itself and leaves the RFC 5530 codes at the
    /// start of the text. Read the fields directly once async-imap exposes
    /// them (chatmail/async-imap#157).
    fn from_async_imap(formatted: &str, bad: bool) -> Self {
        let fields = formatted
            .strip_prefix("outcome: Outcome { code: ")
            .and_then(|outcome| outcome.strip_suffix(" }"))
            .and_then(|outcome| outcome.split_once(", information: "))
            .or_else(|| formatted.strip_prefix("code: ")?.split_once(", info: "));
        let parsed = fields.and_then(|(code, info)| {
            let text = match info {
                "None" => String::new(),
                quoted => read_debug_str(quoted.strip_prefix("Some(")?.strip_suffix(')')?)?,
            };
            Some((code, text))
        });
        let Some((code, text)) = parsed else {
            return Self {
                bad,
                code: None,
                text: formatted.to_owned(),
            };
        };
        let code = match code.strip_prefix("Some(") {
            Some(name) => Some(response_code_name(name)),
            None => leading_response_code(&text),
        };
        Self { bad, code, text }
    }

    /// The reply in a tagged response read without async-imap's help.
    fn from_outcome(bad: bool, outcome: &async_imap::imap_proto::Outcome<'_>) -> Self {
        let text = outcome
            .information
            .as_deref()
            .unwrap_or_default()
            .to_owned();
        let code = match &outcome.code {
            Some(code) => Some(response_code_name(&format!("{code:?}"))),
            None => leading_response_code(&text),
        };
        Self { bad, code, text }
    }

    /// The server's text for an error message. Over an unencrypted
    /// connection it is marked as unverified, as RFC 9051 7.1 asks for
    /// alerts.
    fn quoted(&self, encrypted: bool) -> String {
        match self.text.trim() {
            "" => String::new(),
            text if encrypted => format!(" ({text})"),
            text => format!(" (unverified reply over an unencrypted connection: {text})"),
        }
    }
}

const NO: &str = "NO";
const BAD: &str = "BAD";

/// The reply as the server wrote it, such as
/// `NO [NONEXISTENT] Unknown Mailbox: Old (Failure)`.
impl std::fmt::Display for ServerReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.bad { BAD } else { NO })?;
        let text = self.text.trim();
        // imap-proto takes the codes it knows out of the text.
        if let Some(code) = &self.code
            && leading_response_code(text).is_none()
        {
            write!(f, " [{code}]")?;
        }
        if !text.is_empty() {
            write!(f, " {text}")?;
        }
        Ok(())
    }
}

/// The name of a response code imap-proto parsed, from its `{:?}` form:
/// TRYCREATE from `TryCreate`, UIDNEXT from `UidNext(5)`.
fn response_code_name(debug: &str) -> String {
    debug
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase()
}

/// The error for a command async-imap reports as failed. A tagged NO or BAD
/// turns down only that command and leaves the connection in step for the
/// next one; anything else may have left it mid-response.
pub(crate) fn command_error(error: async_imap::error::Error) -> CoreError {
    use async_imap::error::Error;
    match error {
        Error::No(formatted) => refusal(ServerReply::from_async_imap(&formatted, false)),
        Error::Bad(formatted) => refusal(ServerReply::from_async_imap(&formatted, true)),
        error => CoreError::Imap(error.to_string()),
    }
}

fn refusal(reply: ServerReply) -> CoreError {
    match LimitKind::in_text(&reply.text) {
        // Only words that clearly ask to slow down count here: a code alone
        // can be about the command, as LIMIT is about too many flags in RFC
        // 5530's own example.
        Some(kind) => CoreError::RateLimited {
            service: "the server".to_owned(),
            kind,
            retry_after: suggested_backoff(&reply.text),
            detail: reply.to_string(),
        },
        None => CoreError::ImapRefused(reply.to_string()),
    }
}

/// The wait Exchange Online names when it throttles a connection, as in
/// "Request is throttled. Suggested Backoff Time: 165839 milliseconds".
fn suggested_backoff(text: &str) -> Option<std::time::Duration> {
    let text = text.to_ascii_lowercase();
    let rest = text.split_once("suggested backoff time:")?.1.trim_start();
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .map_or(rest, |end| &rest[..end]);
    let amount: u64 = digits.parse().ok()?;
    let unit = rest[digits.len()..].trim_start();
    Some(if unit.starts_with("ms") || unit.starts_with("milli") {
        std::time::Duration::from_millis(amount)
    } else {
        std::time::Duration::from_secs(amount)
    })
}

/// The response code at the start of a reply's text, such as UNAVAILABLE in
/// "[UNAVAILABLE] Try again later" (RFC 5530).
fn leading_response_code(text: &str) -> Option<String> {
    let rest = text.strip_prefix('[')?;
    let atom = &rest[..rest.find([']', ' '])?];
    (!atom.is_empty()
        && atom
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then(|| atom.to_ascii_uppercase())
}

/// The response code of a refusal, as [`CoreError::ImapRefused`] quotes it.
fn refusal_code(reply: &str) -> Option<String> {
    leading_response_code(reply.split_once(' ')?.1)
}

/// The server's own words in a refusal, as [`CoreError::ImapRefused`] quotes
/// it, without the response code. What the app itself says there starts with
/// neither NO nor BAD.
pub(crate) fn server_words(reply: &str) -> Option<&str> {
    let (NO | BAD, text) = reply.split_once(' ')? else {
        return None;
    };
    let words = match leading_response_code(text) {
        Some(_) => text.split_once(']')?.1.trim(),
        None => text.trim(),
    };
    (!words.is_empty()).then_some(words)
}

/// Whether a server refused a command only for now: with UNAVAILABLE, as part
/// of it is down, or INUSE, as something else holds the mailbox (RFC 5530).
pub(crate) fn refused_for_now(reply: &str) -> bool {
    matches!(
        refusal_code(reply).as_deref(),
        Some("UNAVAILABLE" | "INUSE")
    )
}

/// Whether a server refused a command over a mailbox, and so for all messages
/// it names: there is no such mailbox, or the user may not do that there (RFC
/// 9051's TRYCREATE, RFC 5530's NONEXISTENT and NOPERM).
pub(crate) fn refused_mailbox(reply: &str) -> bool {
    matches!(
        refusal_code(reply).as_deref(),
        Some("TRYCREATE" | "NONEXISTENT" | "NOPERM")
    )
}

/// Read back a string written with `{:?}`.
fn read_debug_str(quoted: &str) -> Option<String> {
    let mut chars = quoted.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        text.push(match c {
            '\\' => match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '0' => '\0',
                escaped @ ('\\' | '"' | '\'') => escaped,
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let hex: String = chars.by_ref().take_while(|&c| c != '}').collect();
                    char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
                }
                _ => return None,
            },
            c => c,
        });
    }
    Some(text)
}

/// Why a server did not sign in, sorted by RFC 5530 the way Thunderbird,
/// K-9 Mail, Evolution and Geary sort it: only a refusal without a code, or
/// with one about the credentials, says they are wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SignInFailure {
    /// The credentials weren't accepted, and trying again won't help: a NO
    /// without a code or with AUTHENTICATIONFAILED, AUTHORIZATIONFAILED or
    /// EXPIRED, a BAD, or an ALERT the user has to read (RFC 3501 7.1).
    Rejected(ServerReply),
    /// UNAVAILABLE: the server can't check credentials right now, and they
    /// may well be right.
    Unavailable(ServerReply),
    /// Another response code: a server problem new credentials won't fix.
    Refused(ServerReply),
    /// The server asked to wait: too many connections or requests for now,
    /// or the mailbox in use (LIMIT, INUSE, or words that say so, even in
    /// an ALERT). Signing in again at once would only count against it.
    Limited(ServerReply, LimitKind),
    /// The username or password has a line break, so nothing was sent.
    Unsendable,
    /// The connection failed before the server answered. Not a refusal.
    Transport(String),
}

impl SignInFailure {
    fn from_imap(error: async_imap::error::Error) -> Self {
        use async_imap::error::Error;
        let reply = match error {
            Error::No(formatted) => ServerReply::from_async_imap(&formatted, false),
            Error::Bad(formatted) => ServerReply::from_async_imap(&formatted, true),
            Error::Validate(_) => return Self::Unsendable,
            error => return Self::Transport(error.to_string()),
        };
        if let Some(kind) = LimitKind::in_text(&reply.text) {
            return Self::Limited(reply, kind);
        }
        match reply.code.as_deref() {
            _ if reply.bad => Self::Rejected(reply),
            None | Some("AUTHENTICATIONFAILED" | "AUTHORIZATIONFAILED" | "EXPIRED" | "ALERT") => {
                Self::Rejected(reply)
            }
            Some("UNAVAILABLE") => Self::Unavailable(reply),
            // At sign-in these are about the account, not a command: Dovecot
            // 2.4 refuses connections over its limit with LIMIT.
            Some("LIMIT") => Self::Limited(reply, LimitKind::Requests),
            Some("INUSE") => Self::Limited(reply, LimitKind::Busy),
            Some(_) => Self::Refused(reply),
        }
    }

    /// Whether LOGIN may still work after AUTHENTICATE PLAIN failed this
    /// way. Some servers announce AUTH=PLAIN and then refuse it (K-9 Mail
    /// #2648 and #9406), and RFC 9051 6.2.3 allows LOGIN once AUTHENTICATE
    /// has failed. A coded rejection after the credentials went out is
    /// final, though: RFC 5530 says retrying the same credentials is
    /// pointless, and every try counts against the server's lockout limits.
    fn allows_login_after_plain(&self, credentials_sent: bool) -> bool {
        match self {
            Self::Transport(_) | Self::Unavailable(_) | Self::Limited(..) | Self::Unsendable => {
                false
            }
            _ if !credentials_sent => true,
            Self::Rejected(reply) => reply.bad || reply.code.is_none(),
            Self::Refused(_) => false,
        }
    }

    /// The error for a password sign-in. Only a rejection waits for the
    /// user; anything else is retried like other connection problems.
    fn into_error(self, target: SignInTarget<'_>, user: &str) -> CoreError {
        let host = target.host;
        match self {
            Self::Rejected(reply) => {
                let quoted = reply.quoted(target.encrypted);
                CoreError::Auth(match reply.code.as_deref() {
                    Some("EXPIRED") => {
                        format!("{host} says the password for {user} has expired{quoted}")
                    }
                    _ if reply.bad => {
                        format!("{host} did not accept the sign-in for {user}{quoted}")
                    }
                    _ => format!("{host} rejected the username {user} or its password{quoted}"),
                })
            }
            Self::Unavailable(reply) => CoreError::Imap(format!(
                "{host} can't check sign-ins right now{}",
                reply.quoted(target.encrypted)
            )),
            Self::Refused(reply) => CoreError::Imap(format!(
                "{host} refused the sign-in for {user}{}",
                reply.quoted(target.encrypted)
            )),
            Self::Limited(reply, kind) => CoreError::RateLimited {
                service: host.to_owned(),
                kind,
                retry_after: suggested_backoff(&reply.text),
                detail: reply.to_string(),
            },
            Self::Unsendable => CoreError::Auth(format!(
                "the username or password for {host} has a line break, which can't be sent"
            )),
            Self::Transport(detail) => CoreError::Imap(format!(
                "connection to {host} failed while signing in: {detail}"
            )),
        }
    }
}

/// OAuth sign-in failures. Exchange Online sometimes accepts the OAuth
/// identity but fails to attach the resulting IMAP session to the mailbox,
/// answering "User is authenticated but not connected." That is a transient
/// mailbox/backend failure, not evidence that the refresh token was revoked,
/// so it stays out of `Auth` and the sync actor uses its normal reconnect
/// backoff instead of pausing indefinitely in `needs_reauth`.
fn xoauth2_error(
    target: SignInTarget<'_>,
    user: &str,
    error: async_imap::error::Error,
) -> CoreError {
    match SignInFailure::from_imap(error) {
        SignInFailure::Rejected(reply)
            if reply
                .text
                .to_ascii_lowercase()
                .contains("user is authenticated but not connected") =>
        {
            CoreError::Imap(format!(
                "{} signed in {user} but could not open the mailbox{}",
                target.host,
                reply.quoted(target.encrypted)
            ))
        }
        SignInFailure::Rejected(reply) => CoreError::Auth(format!(
            "{} rejected the OAuth sign-in for {user}{}",
            target.host,
            reply.quoted(target.encrypted)
        )),
        failure => failure.into_error(target, user),
    }
}

impl async_imap::Authenticator for XOAuth2Authenticator {
    type Response = String;
    fn process(&mut self, challenge: &[u8]) -> Self::Response {
        if !self.sent_initial {
            // First challenge (empty `+`): send the base64 XOAUTH2 credential.
            self.sent_initial = true;
            return self.response.clone();
        }
        // Auth failed: the server sent an error challenge (a base64 JSON blob
        // like {"status":"...","schemes":"Bearer",...}). Per SASL XOAUTH2
        // (RFC 7628) the client MUST reply with an EMPTY response so the server
        // can emit the tagged `NO <reason>`. Echoing the credential again makes
        // Gmail/Outlook keep issuing error challenges, deadlocking the exchange
        // until the socket times out (the "sync never starts" hang).
        tracing::warn!(
            challenge = %String::from_utf8_lossy(challenge),
            "imap xoauth2: server rejected token; replying empty to surface the error"
        );
        String::new()
    }
}

/// SASL PLAIN (RFC 4616): one message with the username and password as
/// UTF-8, which LOGIN's quoted strings can't carry to IMAP4rev1 servers.
struct PlainAuthenticator {
    message: String,
    /// Set once the server asked for the credentials, so a refusal tells
    /// whether they were sent.
    challenged: Arc<AtomicBool>,
}

impl async_imap::Authenticator for PlainAuthenticator {
    type Response = String;
    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        // PLAIN has a single message. A further challenge can only come
        // before a failure, and an empty reply lets the server send it.
        if self.challenged.swap(true, Ordering::Relaxed) {
            return String::new();
        }
        std::mem::take(&mut self.message)
    }
}

/// What a server announced before sign-in that decides how to sign in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SignInCapabilities {
    /// AUTH=PLAIN: SASL PLAIN is offered.
    plain: bool,
    /// LOGINDISABLED: the LOGIN command must not be sent (RFC 9051 6.2.3).
    login_disabled: bool,
}

impl SignInCapabilities {
    fn add(&mut self, capabilities: &[async_imap::imap_proto::Capability<'_>]) {
        use async_imap::imap_proto::Capability;
        for capability in capabilities {
            match capability {
                Capability::Auth(mechanism) if mechanism.eq_ignore_ascii_case("PLAIN") => {
                    self.plain = true;
                }
                Capability::Atom(name) if name.eq_ignore_ascii_case("LOGINDISABLED") => {
                    self.login_disabled = true;
                }
                _ => {}
            }
        }
    }
}

/// Servers, as "host:port", whose AUTH=PLAIN failed where LOGIN then worked.
/// Later connections go straight to LOGIN, so a broken mechanism doesn't add
/// a failed sign-in, which servers count toward lockouts, to every
/// reconnect.
static PLAIN_UNUSABLE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn server_key(target: SignInTarget<'_>) -> String {
    format!("{}:{}", target.host.to_ascii_lowercase(), target.port)
}

/// Sign in with a password: SASL PLAIN when the server offers it and LOGIN
/// only as the last resort (RFC 9051 6.2.3), like Thunderbird and K-9 Mail.
/// An account set to one `method` (#252) signs in that way only, even
/// unannounced, but over an unencrypted connection only as the server offers.
async fn sign_in_with_password<T>(
    client: async_imap::Client<T>,
    target: SignInTarget<'_>,
    user: &str,
    password: &str,
    capabilities: SignInCapabilities,
    method: crate::models::LoginMethod,
) -> Result<async_imap::Session<T>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use crate::models::LoginMethod;
    let key = server_key(target);
    let plain_unusable = PLAIN_UNUSABLE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&key);
    let mut client = client;
    let mut plain_failure = None;
    let host = target.host;
    let try_plain = match method {
        LoginMethod::Plain => capabilities.plain || target.encrypted,
        LoginMethod::Login => false,
        LoginMethod::Automatic | LoginMethod::None => capabilities.plain && !plain_unusable,
    };
    if method == LoginMethod::Plain && !try_plain {
        return Err(CoreError::Imap(if capabilities.login_disabled {
            format!(
                "{host} accepts passwords only over an encrypted connection. Choose STARTTLS or SSL/TLS."
            )
        } else {
            format!(
                "{host} doesn't offer PLAIN sign-in without encryption. Choose STARTTLS or SSL/TLS, or another sign-in method."
            )
        }));
    }
    if try_plain {
        let challenged = Arc::new(AtomicBool::new(false));
        let authenticator = PlainAuthenticator {
            message: format!("\0{user}\0{password}"),
            challenged: challenged.clone(),
        };
        match client.authenticate("PLAIN", authenticator).await {
            Ok(session) => return Ok(session),
            Err((error, returned)) => {
                let failure = SignInFailure::from_imap(error);
                if method == LoginMethod::Plain
                    || capabilities.login_disabled
                    || !failure.allows_login_after_plain(challenged.load(Ordering::Relaxed))
                {
                    return Err(failure.into_error(target, user));
                }
                tracing::info!(
                    host = target.host,
                    "imap connect: AUTHENTICATE PLAIN failed; trying LOGIN"
                );
                plain_failure = Some(failure);
                client = returned;
            }
        }
    }
    if capabilities.login_disabled {
        return Err(CoreError::Imap(match (method, target.encrypted) {
            (LoginMethod::Login, true) => {
                format!("{host} doesn't offer LOGIN sign-in. Choose another sign-in method.")
            }
            (LoginMethod::Login, false) if capabilities.plain => format!(
                "{host} doesn't offer LOGIN sign-in without encryption. Choose STARTTLS or SSL/TLS, or another sign-in method."
            ),
            (_, true) => format!("{host} offers no sign-in with a password"),
            (_, false) => format!(
                "{host} accepts passwords only over an encrypted connection. Choose STARTTLS or SSL/TLS."
            ),
        }));
    }
    match client.login(user, password).await {
        Ok(session) => {
            if plain_failure.is_some() {
                PLAIN_UNUSABLE
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key);
            }
            Ok(session)
        }
        Err((error, _)) => {
            let failure = match (SignInFailure::from_imap(error), plain_failure) {
                // A server may hang up instead of answering LOGIN after a
                // failed AUTHENTICATE (K-9 Mail #6762); then PLAIN's answer
                // is the one to report.
                (SignInFailure::Transport(_), Some(plain)) => plain,
                (failure, _) => failure,
            };
            Err(failure.into_error(target, user))
        }
    }
}

/// Connect with TLS from the first byte, trusting only the system roots,
/// through the app's proxy.
pub async fn connect(host: &str, port: u16, creds: ImapCredentials) -> Result<Session> {
    use crate::models::{ConnectionSecurity, MailConnectionSettings};
    connect_with_settings(
        host,
        port,
        creds,
        &MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls),
    )
    .await
}

/// Connect as `settings` say, through the app's proxy.
pub async fn connect_with_settings(
    host: &str,
    port: u16,
    creds: ImapCredentials,
    settings: &crate::models::MailConnectionSettings,
) -> Result<Session> {
    connect_as(net::proxy::Owner::App, host, port, creds, settings).await
}

/// Connect as `settings` say, through the proxy of `owner`.
pub async fn connect_as(
    owner: net::proxy::Owner,
    host: &str,
    port: u16,
    creds: ImapCredentials,
    settings: &crate::models::MailConnectionSettings,
) -> Result<Session> {
    let (session, _) = connect_offered(Traffic::Little, owner, host, port, creds, settings).await?;
    Ok(session)
}

/// How much a connection is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Traffic {
    /// Watching a mailbox, single messages, changes.
    Little,
    /// Half a megabyte and more to download. That is worth one more round
    /// trip and about 50 KB of memory for having it compressed, if the
    /// server offers that.
    Bulk,
}

/// [`connect_as`] for `traffic`, with what the server offers once signed in,
/// unless it didn't say.
pub async fn connect_offered(
    traffic: Traffic,
    owner: net::proxy::Owner,
    host: &str,
    port: u16,
    creds: ImapCredentials,
    settings: &crate::models::MailConnectionSettings,
) -> Result<(Session, Option<ServerCapabilities>)> {
    if traffic == Traffic::Bulk {
        let connected =
            connect_in_time(traffic, owner, host, port, creds.clone(), settings).await?;
        if let Some(connected) = connected {
            return Ok(connected);
        }
    }
    connect_in_time(Traffic::Little, owner, host, port, creds, settings)
        .await?
        .ok_or_else(|| CoreError::Imap(format!("connect {host}:{port}: no connection")))
}

/// Returns no session if compression broke the connection. Only a connection
/// for [`Traffic::Bulk`] asks for it.
async fn connect_in_time(
    traffic: Traffic,
    owner: net::proxy::Owner,
    host: &str,
    port: u16,
    creds: ImapCredentials,
    settings: &crate::models::MailConnectionSettings,
) -> Result<Option<(Session, Option<ServerCapabilities>)>> {
    // Bound the whole handshake so a silent stall (server never sends the
    // greeting, or an AUTHENTICATE that never gets a tagged response) surfaces
    // as an error instead of hanging the sync actor forever.
    const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    let timeout = net::timeouts::stretch(CONNECT_TIMEOUT, settings.server_timeout());
    tokio::time::timeout(
        timeout,
        connect_inner(traffic, owner, host, port, creds, settings),
    )
    .await
    .map_err(|_| {
        tracing::warn!(%host, port, seconds = timeout.as_secs(), "imap connect: timed out");
        CoreError::Imap(format!(
            "connect {host}:{port}: timed out after {}s",
            timeout.as_secs()
        ))
    })?
}

async fn connect_inner(
    traffic: Traffic,
    owner: net::proxy::Owner,
    host: &str,
    port: u16,
    creds: ImapCredentials,
    settings: &crate::models::MailConnectionSettings,
) -> Result<Option<(Session, Option<ServerCapabilities>)>> {
    use crate::models::ConnectionSecurity;
    let security = settings.incoming_security;
    if !security.is_encrypted() && matches!(creds, ImapCredentials::XOAuth2 { .. }) {
        return Err(CoreError::Tls(
            "OAuth sign-in needs an encrypted connection.".into(),
        ));
    }
    let connector = net::tls::connector(
        &settings.trusted_certificate_pem,
        &settings.certificate_exceptions,
        &settings.dhe_servers,
        host,
        port,
    )?;
    let scheme = if security == ConnectionSecurity::Tls {
        "imaps"
    } else {
        "imap"
    };
    let tcp = net::proxy::connect_for(owner, scheme, host, port)
        .await
        .map_err(|e| CoreError::Imap(format!("connect {host}:{port}: {e}")))?;
    let stream = match security {
        ConnectionSecurity::Tls => tls_handshake(&connector, tcp, host, port).await?,
        ConnectionSecurity::Starttls => {
            // Required upgrade: never send credentials if STARTTLS is rejected.
            let tcp = start_tls(tcp).await?;
            tls_handshake(&connector, tcp, host, port).await?
        }
        ConnectionSecurity::None => MailStream::Plain(tcp),
    };
    let mut client = async_imap::Client::new(ImapStream::new(stream));
    // STARTTLS has already consumed the greeting; no second greeting follows,
    // and what the server announced before TLS can't be trusted (RFC 9051
    // 6.2.1).
    let announced = if security == ConnectionSecurity::Starttls {
        None
    } else {
        read_greeting(&mut client).await?
    };

    let target = SignInTarget {
        host,
        port,
        encrypted: security.is_encrypted(),
    };
    let mut session = match creds {
        ImapCredentials::Password { user, password } => {
            let capabilities = match announced {
                Some(capabilities) => capabilities,
                None => request_capabilities(&mut client).await?,
            };
            sign_in_with_password(
                client,
                target,
                &user,
                &password,
                capabilities,
                settings.incoming_login,
            )
            .await?
        }
        ImapCredentials::XOAuth2 { user, access_token } => {
            let auth = XOAuth2Authenticator {
                response: crate::oauth::xoauth2::raw_response(&user, &access_token),
                sent_initial: false,
            };
            client
                .authenticate("XOAUTH2", auth)
                .await
                .map_err(|(error, _)| xoauth2_error(target, &user, error))?
        }
    };
    let (offered, usable) = introduce(&mut session, traffic, target).await;
    tracing::debug!(%host, "imap connect: authenticated");
    Ok(usable.then_some((session, offered)))
}

async fn tls_handshake(
    connector: &TlsConnector,
    tcp: TcpStream,
    host: &str,
    port: u16,
) -> Result<MailStream> {
    let tls = net::tls::handshake(connector, tcp, host)
        .await
        .map_err(|e| net::tls::handshake_error("IMAP", host, port, &e))?;
    Ok(MailStream::Tls(Box::new(tls)))
}

/// Ask what the server offers for sign-in, before any credentials are sent:
/// SASL PLAIN, and whether LOGIN is disabled, as servers that accept
/// passwords only over TLS announce on unencrypted connections.
async fn request_capabilities<T>(client: &mut async_imap::Client<T>) -> Result<SignInCapabilities>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::{Response, Status};
    use tokio::io::AsyncWriteExt;
    // async-imap has no CAPABILITY command before sign-in, so send it with a
    // tag its own counter (A0001, A0002, ...) never produces. Nothing else has
    // been sent yet, so no buffered command can interleave with it.
    const TAG: &str = "flectar0";
    let stream = client.get_mut();
    stream
        .write_all(format!("{TAG} CAPABILITY\r\n").as_bytes())
        .await
        .map_err(|e| CoreError::Imap(format!("CAPABILITY: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| CoreError::Imap(format!("CAPABILITY: {e}")))?;
    let mut announced = SignInCapabilities::default();
    loop {
        let response = client
            .read_response()
            .await
            .map_err(|e| CoreError::Imap(e.to_string()))?
            .ok_or_else(|| CoreError::Imap("Server closed during CAPABILITY.".into()))?;
        match response.parsed() {
            Response::Capabilities(capabilities) => announced.add(capabilities),
            Response::Done {
                tag,
                status,
                outcome,
            } if tag.0 == TAG => {
                return match status {
                    Status::Ok => Ok(announced),
                    _ => Err(CoreError::Imap(format!(
                        "CAPABILITY failed: {}",
                        outcome.information.as_deref().unwrap_or_default()
                    ))),
                };
            }
            _ => {}
        }
    }
}

/// What to tell when the first line isn't an IMAP greeting, as on the port of
/// an SMTP or POP3 server (#1812). It shows for a new account, and for one
/// whose server has a problem after years with the right port.
const NOT_IMAP: &str = "The server didn't answer as an IMAP server does. If this account worked \
     before, the server may have a problem. Otherwise check the server port and security mode.";

/// The longest line read before TLS: the greeting and the answer to
/// STARTTLS.
const MAX_PRE_TLS_LINE: u64 = 8 * 1024;

/// Ask the server to start TLS (RFC 9051 section 6.2.1) and return the
/// connection once it agreed. The exchange is read on a buffer of its own,
/// so anything the server sent after its answer is seen: a correct server
/// sends nothing until the handshake, and bytes that arrive before it could
/// come from someone on the path, who could have them read as the server's
/// first words inside TLS (RFC 2595 section 2.2). POP3 and ManageSieve
/// refuse them too.
async fn start_tls(tcp: TcpStream) -> Result<TcpStream> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    async fn line(reader: &mut BufReader<TcpStream>) -> Result<String> {
        let mut line = String::new();
        let read = (&mut *reader)
            .take(MAX_PRE_TLS_LINE)
            .read_line(&mut line)
            .await
            .map_err(|error| CoreError::Imap(format!("IMAP STARTTLS: {error}")))?;
        if read == 0 || !line.ends_with('\n') {
            return Err(CoreError::Imap(
                "The server closed the connection, or sent an overlong line, before TLS.".into(),
            ));
        }
        Ok(line)
    }
    fn starts_with(line: &str, prefix: &str) -> bool {
        line.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    }
    let mut reader = BufReader::new(tcp);
    // A PREAUTH greeting is refused too: STARTTLS isn't allowed once signed
    // in, and nothing should go unencrypted.
    let greeting = line(&mut reader).await?;
    if !greeting.starts_with("* ") {
        return Err(CoreError::Imap(NOT_IMAP.into()));
    }
    if !starts_with(&greeting, "* OK") {
        return Err(CoreError::Imap(format!(
            "The server didn't greet as IMAP expects: {}",
            greeting.trim_end()
        )));
    }
    reader
        .get_mut()
        .write_all(b"a1 STARTTLS\r\n")
        .await
        .map_err(|error| CoreError::Imap(format!("IMAP STARTTLS: {error}")))?;
    loop {
        let answer = line(&mut reader).await?;
        if starts_with(&answer, "a1 ") {
            if !starts_with(&answer, "a1 OK") {
                return Err(CoreError::Tls(format!(
                    "IMAP STARTTLS was rejected: {}. Check the server port and security mode.",
                    answer.trim_end()
                )));
            }
            break;
        }
        // Untagged data may come first, but never a literal.
        if !answer.starts_with("* ") || answer.trim_end().ends_with('}') {
            return Err(CoreError::Imap(format!(
                "IMAP STARTTLS got an unexpected answer: {}",
                answer.trim_end()
            )));
        }
    }
    if !reader.buffer().is_empty() {
        return Err(CoreError::Tls(
            "Data arrived before the TLS handshake, which a correct server never sends. The connection may be tampered with.".into(),
        ));
    }
    Ok(reader.into_inner())
}

/// Read the greeting, and the capabilities it announces if it does (RFC 9051
/// 7.1 lets a greeting carry a CAPABILITY response code).
async fn read_greeting<T>(client: &mut async_imap::Client<T>) -> Result<Option<SignInCapabilities>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::{Response, ResponseCode};
    let greeting = client
        .read_response()
        .await
        .map_err(|error| match error.kind() {
            // async-imap reports a line it can't parse this way, with the
            // bytes of the line in the text.
            std::io::ErrorKind::Other => CoreError::Imap(NOT_IMAP.into()),
            _ => CoreError::Imap(error.to_string()),
        })?
        .ok_or_else(|| CoreError::Imap("Server closed before the IMAP greeting.".into()))?;
    match greeting.parsed() {
        Response::Data { outcome, .. } => Ok(match &outcome.code {
            Some(ResponseCode::Capabilities(capabilities)) => {
                let mut announced = SignInCapabilities::default();
                announced.add(capabilities);
                Some(announced)
            }
            _ => None,
        }),
        // A POP3 server's "+OK" parses as IMAP, but doesn't greet.
        _ => Err(CoreError::Imap(NOT_IMAP.into())),
    }
}

/// What follows a sign-in: naming the app to servers that ask for it, and
/// having mail compressed on a connection for a lot of it. Returns what the
/// server offers, which this asks for first, and whether the session can go on.
async fn introduce(
    session: &mut Session,
    traffic: Traffic,
    target: SignInTarget<'_>,
) -> (Option<ServerCapabilities>, bool) {
    // The surrounding connection deadline bounds these best-effort commands.
    // A standards-compliant server should answer CAPABILITY, but failure to
    // identify must not make an otherwise usable account incompatible.
    let capabilities = match session.capabilities().await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            tracing::warn!(%error, "imap connect: could not query ID capability");
            return (None, true);
        }
    };
    let offered = Some(ServerCapabilities::of(&capabilities));
    let takes_id = capabilities.has_str("ID");
    let server = server_key(target);
    if traffic == Traffic::Bulk
        && capabilities.has_str("COMPRESS=DEFLATE")
        && !compress::unusable(&server)
    {
        let usable = compress::start(session, &server, takes_id).await;
        return (offered, usable);
    }
    if takes_id {
        let _ = identify_client(session).await;
    }
    (offered, true)
}

/// Identify Flectar Mail to servers that implement RFC 2971. Some services
/// accept authentication but reject mailbox access until the client sends this
/// command. Keep the payload limited to public application metadata.
async fn identify_client<T>(session: &mut async_imap::Session<T>) -> async_imap::error::Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let answer = session
        .id([
            ("name", Some("Flectar Mail")),
            ("version", Some(env!("CARGO_PKG_VERSION"))),
            ("vendor", Some("Flectar")),
        ])
        .await;
    match answer {
        Ok(_) => {
            tracing::debug!("imap connect: client identity accepted");
            Ok(())
        }
        Err(error) => {
            tracing::warn!(%error, "imap connect: server rejected client identity");
            Err(error)
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteFolder {
    pub name: String,
    pub delimiter: Option<String>,
    /// Lowercased attributes, e.g. "\\sent", "\\noselect".
    pub attributes: Vec<String>,
}

/// Decode the modified UTF-7 form used by traditional IMAP mailbox names.
/// Servers that advertise UTF8=ACCEPT may already return UTF-8; text without
/// modified UTF-7 runs passes through unchanged.
pub fn decode_mailbox_name(name: &str) -> String {
    let mut decoded = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let Some(end) = rest.find('-') else {
            decoded.push('&');
            decoded.push_str(rest);
            return decoded;
        };
        let encoded = &rest[..end];
        rest = &rest[end + 1..];
        if encoded.is_empty() {
            decoded.push('&');
            continue;
        }
        let standard = encoded.replace(',', "/");
        let Ok(bytes) = STANDARD_NO_PAD.decode(standard) else {
            decoded.push('&');
            decoded.push_str(encoded);
            decoded.push('-');
            continue;
        };
        if !bytes.len().is_multiple_of(2) {
            decoded.push('&');
            decoded.push_str(encoded);
            decoded.push('-');
            continue;
        }
        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair));
        let text = char::decode_utf16(units).collect::<std::result::Result<String, _>>();
        match text {
            Ok(text) => decoded.push_str(&text),
            Err(_) => {
                decoded.push('&');
                decoded.push_str(encoded);
                decoded.push('-');
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

/// Encode a user-entered mailbox name for an IMAP server that uses modified
/// UTF-7. Printable ASCII is kept verbatim, except `&`, which is represented
/// by the special `&-` sequence.
pub fn encode_mailbox_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    let mut unicode_run = String::new();
    let flush = |run: &mut String, output: &mut String| {
        if run.is_empty() {
            return;
        }
        let bytes = run
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        output.push('&');
        output.push_str(&STANDARD_NO_PAD.encode(bytes).replace('/', ","));
        output.push('-');
        run.clear();
    };
    for character in name.chars() {
        if (' '..='~').contains(&character) {
            flush(&mut unicode_run, &mut encoded);
            if character == '&' {
                encoded.push_str("&-");
            } else {
                encoded.push(character);
            }
        } else {
            unicode_run.push(character);
        }
    }
    flush(&mut unicode_run, &mut encoded);
    encoded
}

pub async fn list_folders(session: &mut Session) -> Result<Vec<RemoteFolder>> {
    with_deadline("LIST", METADATA_TIMEOUT, list_folders_inner(session)).await
}

pub(crate) enum RootDelimiter {
    Flat,
    Separator(String),
    Unknown,
}

/// LIST "" "" asks about the root even when it has no mailboxes yet
/// (RFC 9051, 6.3.9). Only an explicit NIL establishes flat names.
pub(crate) async fn root_delimiter(session: &mut Session) -> Result<RootDelimiter> {
    with_deadline("LIST", METADATA_TIMEOUT, async {
        let mut names = session.list(None, None).await.map_err(command_error)?;
        let mut root = None;
        while let Some(item) = names.next().await {
            let name = item.map_err(command_error)?;
            let delimiter = name.delimiter().map(str::to_owned);
            if root.as_ref().is_some_and(|known| known != &delimiter) {
                return Err(CoreError::Imap(
                    "LIST returned conflicting root delimiters".into(),
                ));
            }
            root = Some(delimiter);
        }
        // async-imap ends the stream on a tagged NO or BAD too. A quoted
        // backslash can arrive still escaped. Neither establishes flat names.
        Ok(match root {
            Some(None) => RootDelimiter::Flat,
            Some(Some(value)) if value != "\\" && value.chars().count() == 1 => {
                RootDelimiter::Separator(value)
            }
            _ => RootDelimiter::Unknown,
        })
    })
    .await
}

async fn list_folders_inner(session: &mut Session) -> Result<Vec<RemoteFolder>> {
    let mut out = Vec::new();
    {
        let mut stream = session
            .list(Some(""), Some("*"))
            .await
            .map_err(command_error)?;
        while let Some(item) = stream.next().await {
            let name = item.map_err(command_error)?;
            let attributes = name
                .attributes()
                .iter()
                .map(|a| format!("{a:?}").to_lowercase())
                .collect();
            out.push(RemoteFolder {
                name: name.name().to_string(),
                delimiter: name.delimiter().map(|d| d.to_string()),
                attributes,
            });
        }
    }
    Ok(out)
}

/// The names of the mailboxes the user subscribed to that match `pattern`
/// (RFC 9051 6.3.7). A subscription can outlive its mailbox, so a name here
/// may name none. Every IMAP4rev1 server answers LSUB; RFC 9051 deprecates it
/// in favour of LIST (SUBSCRIBED), which a server that turns LSUB down is
/// asked instead.
pub async fn list_subscribed(session: &mut Session, pattern: &str) -> Result<HashSet<String>> {
    with_deadline(
        "LSUB",
        METADATA_TIMEOUT,
        list_subscribed_inner(session, pattern),
    )
    .await
}

async fn list_subscribed_inner(session: &mut Session, pattern: &str) -> Result<HashSet<String>> {
    let pattern = quoted_mailbox(pattern)
        .ok_or_else(|| CoreError::Imap("folder name pattern can't be quoted".into()))?;
    match subscribed_names(session, &format!("LSUB \"\" {pattern}")).await {
        Err(CoreError::ImapRefused(_)) => {
            subscribed_names(session, &format!("LIST (SUBSCRIBED) \"\" {pattern}")).await
        }
        result => result,
    }
}

/// The mailbox names an LSUB or LIST (SUBSCRIBED) `command` lists. Read
/// here rather than through async-imap's `lsub`, whose stream ends at the
/// tagged reply without telling a refusal from an empty list.
async fn subscribed_names(session: &mut Session, command: &str) -> Result<HashSet<String>> {
    use async_imap::imap_proto::{MailboxDatum, NameAttribute, Response, Status};
    let tag = session.run_command(command).await.map_err(command_error)?;
    let mut names = HashSet::new();
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|e| CoreError::Imap(e.to_string()))?
            .ok_or_else(|| CoreError::Imap("connection closed during LSUB".into()))?;
        match response.parsed() {
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                return match status {
                    Status::Ok => Ok(names),
                    _ => Err(refusal(ServerReply::from_outcome(
                        *status == Status::Bad,
                        outcome,
                    ))),
                };
            }
            // imap-proto reads LSUB replies as LIST ones.
            Response::MailboxData(MailboxDatum::List(listed)) => {
                // RFC 5258 also lists subscriptions whose mailbox is gone.
                let gone = listed.name_attributes.iter().any(|attribute| {
                    matches!(attribute, NameAttribute::Extension(name)
                        if name.eq_ignore_ascii_case("\\NonExistent"))
                });
                if !gone {
                    names.insert(listed.name.to_string());
                }
            }
            _ => {}
        }
    }
}

/// Add `name` to the user's subscribed mailboxes, so clients that show only
/// those, this one among them, list it.
pub async fn subscribe(session: &mut Session, name: &str) -> Result<()> {
    with_deadline("SUBSCRIBE", METADATA_TIMEOUT, async {
        session.subscribe(name).await.map_err(command_error)
    })
    .await
}

pub async fn unsubscribe(session: &mut Session, name: &str) -> Result<()> {
    with_deadline("UNSUBSCRIBE", METADATA_TIMEOUT, async {
        session.unsubscribe(name).await.map_err(command_error)
    })
    .await
}

/// `name` as an IMAP quoted string, escaped as APPEND does, or None when it
/// holds a line break or NUL, which no quoted string can carry.
fn quoted_mailbox(name: &str) -> Option<String> {
    if name.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        name.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[derive(Debug, Clone)]
pub struct SelectedFolder {
    pub uid_validity: Option<i64>,
    pub uid_next: Option<i64>,
    pub exists: u32,
    /// PERMANENTFLAGS lists `\*`: any new keyword is kept.
    pub creates_keywords: bool,
    /// The keywords PERMANENTFLAGS lists by name.
    pub permanent_keywords: Vec<String>,
}

impl SelectedFolder {
    /// Whether the mailbox keeps `keyword` for good, so setting it isn't
    /// just for this session (RFC 3501 PERMANENTFLAGS).
    pub fn keeps_keyword(&self, keyword: &str) -> bool {
        self.creates_keywords
            || self
                .permanent_keywords
                .iter()
                .any(|kept| kept.eq_ignore_ascii_case(keyword))
    }
}

pub async fn select(session: &mut Session, folder: &str) -> Result<SelectedFolder> {
    with_deadline("SELECT", METADATA_TIMEOUT, select_inner(session, folder)).await
}

async fn select_inner(session: &mut Session, folder: &str) -> Result<SelectedFolder> {
    let mb = session.select(folder).await.map_err(command_error)?;
    Ok(SelectedFolder {
        uid_validity: mb.uid_validity.map(|v| v as i64),
        uid_next: mb.uid_next.map(|v| v as i64),
        exists: mb.exists,
        creates_keywords: mb
            .permanent_flags
            .iter()
            .any(|flag| matches!(flag, async_imap::types::Flag::MayCreate)),
        permanent_keywords: mb
            .permanent_flags
            .iter()
            .filter_map(|flag| match flag {
                async_imap::types::Flag::Custom(name) => Some(name.to_string()),
                _ => None,
            })
            .collect(),
    })
}

/// Open `folder` read-only (EXAMINE, RFC 9051 6.3.3): nothing done on the
/// connection can change the mailbox, and opening it marks nothing as seen.
pub async fn examine(session: &mut Session, folder: &str) -> Result<()> {
    with_deadline("EXAMINE", METADATA_TIMEOUT, async {
        session
            .examine(folder)
            .await
            .map(drop)
            .map_err(command_error)
    })
    .await
}

#[derive(Debug, Clone, Default)]
pub struct FetchedFlags {
    pub seen: bool,
    pub flagged: bool,
    pub draft: bool,
    pub deleted: bool,
    /// Custom IMAP keywords (used to round-trip user labels).
    pub keywords: Vec<String>,
    /// `$MDNSent`: a read receipt was sent or declined.
    pub mdn_sent: bool,
}

#[derive(Debug, Clone)]
pub struct FetchedHeader {
    pub uid: u32,
    pub flags: FetchedFlags,
    pub internal_date_ms: Option<i64>,
    pub size: Option<u32>,
    pub header_bytes: Vec<u8>,
    /// Derived from BODYSTRUCTURE so the list can flag attachments before the
    /// full body is ever downloaded.
    pub has_attachments: bool,
    /// Selective-fetch plan derived from BODYSTRUCTURE. `None` means the
    /// server omitted or could not parse BODYSTRUCTURE; callers may retry or
    /// fall back only when the user explicitly opens the message.
    pub mime_plan: Option<MimePlan>,
}

/// The flags of one message's FETCH reply.
fn fetched_flags(attributes: &[AttributeValue<'_>]) -> FetchedFlags {
    let mut f = FetchedFlags::default();
    let flags = attributes.iter().flat_map(|attribute| match attribute {
        AttributeValue::Flags(flags) => flags.as_slice(),
        _ => &[],
    });
    for flag in flags.map(|flag| async_imap::types::Flag::from(flag.as_ref())) {
        match flag {
            async_imap::types::Flag::Seen => f.seen = true,
            async_imap::types::Flag::Flagged => f.flagged = true,
            async_imap::types::Flag::Draft => f.draft = true,
            async_imap::types::Flag::Deleted => f.deleted = true,
            async_imap::types::Flag::Custom(name) => {
                // RFC 3503: a read receipt was sent or declined.
                f.mdn_sent |= name.eq_ignore_ascii_case(MDN_SENT);
                f.keywords.push(name.to_string());
            }
            _ => {}
        }
    }
    f
}

/// The keyword recording that a read receipt was sent or declined (RFC 3503).
pub const MDN_SENT: &str = "$MDNSent";

const HEADER_FIELDS: &str = "BODY.PEEK[HEADER.FIELDS (MESSAGE-ID X-FLECTAR-SUBMISSION-ID IN-REPLY-TO REFERENCES SUBJECT FROM REPLY-TO TO CC BCC DATE LIST-ID LIST-POST LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST PRECEDENCE AUTO-SUBMITTED AUTHENTICATION-RESULTS RETURN-PATH DISPOSITION-NOTIFICATION-TO DISPOSITION-NOTIFICATION-OPTIONS IMPORTANCE X-PRIORITY X-MSMAIL-PRIORITY PRIORITY)]";

/// Fetch envelope headers + flags for a UID set (e.g. "100:200" or "5,7,9").
pub async fn fetch_headers(session: &mut Session, uid_set: &str) -> Result<Vec<FetchedHeader>> {
    fetch_headers_with(session, uid_set, &[]).await
}

/// [`fetch_headers`] with the headers `extra` too, such as those the
/// account's rules test (#238). Names are letters, digits and dashes.
pub async fn fetch_headers_with(
    session: &mut Session,
    uid_set: &str,
    extra: &[String],
) -> Result<Vec<FetchedHeader>> {
    let mut headers = Vec::new();
    fetch_headers_into(session, uid_set, extra, &mut headers)
        .await?
        .into_result()?;
    Ok(headers)
}

/// [`fetch_headers_with`] into `out`, which keeps the headers the server sent
/// when it then cut the FETCH short, as the returned end says.
pub async fn fetch_headers_into(
    session: &mut Session,
    uid_set: &str,
    extra: &[String],
    out: &mut Vec<FetchedHeader>,
) -> Result<FetchEnd> {
    with_deadline(
        "UID FETCH headers",
        METADATA_TIMEOUT,
        fetch_headers_inner(session, uid_set, extra, out),
    )
    .await
}

/// The header section a fetch of headers asks for, with `extra` headers.
fn header_section(extra: &[String]) -> String {
    let names = extra
        .iter()
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .map(|name| format!(" {}", name.to_ascii_uppercase()))
        .collect::<String>();
    match HEADER_FIELDS.strip_suffix(")]") {
        Some(start) if !names.is_empty() => format!("{start}{names})]"),
        _ => HEADER_FIELDS.to_owned(),
    }
}

async fn fetch_headers_inner<T>(
    session: &mut async_imap::Session<T>,
    uid_set: &str,
    extra: &[String],
    out: &mut Vec<FetchedHeader>,
) -> Result<FetchEnd>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    // Keep header sync independent from BODYSTRUCTURE: an incompatible MIME
    // response must not prevent historical headers from being stored. MIME
    // plans are fetched separately when preparing or opening message bodies.
    let query = format!(
        "(UID FLAGS INTERNALDATE RFC822.SIZE {})",
        header_section(extra)
    );
    uid_fetch_replies(
        session,
        uid_set,
        &query,
        command_error,
        |uid, attributes| {
            let mime_plan = attributes.iter().find_map(|attribute| match attribute {
                AttributeValue::BodyStructure(structure) => {
                    Some(mime::plan_bodystructure(structure))
                }
                _ => None,
            });
            out.push(FetchedHeader {
                uid,
                flags: fetched_flags(attributes),
                internal_date_ms: fetched_internal_date_ms(attributes),
                size: attributes.iter().find_map(|attribute| match attribute {
                    AttributeValue::Rfc822Size(size) => Some(*size),
                    _ => None,
                }),
                header_bytes: fetched_header(attributes)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default(),
                has_attachments: mime_plan
                    .as_ref()
                    .is_some_and(MimePlan::has_file_attachments),
                mime_plan,
            });
        },
    )
    .await
}

/// The `INTERNALDATE` of one message's FETCH reply, in milliseconds.
fn fetched_internal_date_ms(attributes: &[AttributeValue<'_>]) -> Option<i64> {
    attributes
        .iter()
        .find_map(|attribute| match attribute {
            AttributeValue::InternalDate(date) => Some(date.as_ref()),
            _ => None,
        })
        // RFC 3501's date-time, as async-imap reads it.
        .and_then(|date| chrono::DateTime::parse_from_str(date, "%d-%b-%Y %H:%M:%S %z").ok())
        .map(|date| date.timestamp_millis())
}

/// The header section one message's FETCH reply carries.
fn fetched_header<'a>(attributes: &'a [AttributeValue<'_>]) -> Option<&'a [u8]> {
    use async_imap::imap_proto::{MessageSection, SectionPath};
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::BodySection {
            section: Some(SectionPath::Full(MessageSection::Header)),
            data: Some(header),
            ..
        }
        | AttributeValue::Rfc822Header(Some(header)) => Some(header.as_ref()),
        _ => None,
    })
}

/// The whole message one FETCH reply carries.
fn fetched_body<'a>(attributes: &'a [AttributeValue<'_>]) -> Option<&'a [u8]> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::BodySection {
            section: None,
            data: Some(body),
            ..
        }
        | AttributeValue::Rfc822(Some(body)) => Some(body.as_ref()),
        _ => None,
    })
}

/// A BODYSTRUCTURE-derived selective-fetch plan for one remote UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMimePlan {
    pub uid: u32,
    pub plan: MimePlan,
}

const MIME_PLAN_QUERY: &str = "(UID BODYSTRUCTURE)";

/// Do not include response bytes: they can contain private headers.
fn unparsed_selective_fetch() -> CoreError {
    CoreError::ImapParse("could not parse selective FETCH response".into())
}

fn selective_fetch_error(error: async_imap::error::Error) -> CoreError {
    match error {
        async_imap::error::Error::Parse(_) => unparsed_selective_fetch(),
        // async-imap (0.11 and 0.12) wraps its wire decoder's nom errors in
        // Io(Other) rather than Parse. Match that decoder format only, never
        // NO/BAD or an arbitrary transport error. Keep the embedded response
        // private.
        async_imap::error::Error::Io(ref detail)
            if detail.kind() == std::io::ErrorKind::Other
                && (detail.to_string().starts_with("Error(")
                    || detail.to_string().starts_with("Failure("))
                && detail.to_string().contains(" during parsing of ") =>
        {
            unparsed_selective_fetch()
        }
        error => command_error(error),
    }
}

/// A selective FETCH, whose replies that can't be parsed are an `ImapParse`
/// error, so a caller can fall back to the whole message.
async fn selective_fetch(
    session: &mut Session,
    uid_set: &str,
    query: &str,
    consume: impl FnMut(u32, &[AttributeValue<'_>]),
) -> Result<()> {
    uid_fetch_checked(session, uid_set, query, selective_fetch_error, consume).await
}

/// How a UID FETCH ended, for a caller that keeps the replies of one the
/// server cut short: those came before the end and are good (RFC 2180
/// section 4.1.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchEnd {
    /// The server completed it.
    Done,
    /// The server turned it down (NO or BAD) without asking to wait, after
    /// sending some of the messages or none. Holds its reply.
    Refused(String),
    /// The server closed the session partway (BYE), as Dovecot does by
    /// default for a message it can't read. Holds its reply.
    Closed(String),
}

impl FetchEnd {
    /// The end as an error, for a caller that doesn't keep the replies.
    fn into_result(self) -> Result<()> {
        match self {
            FetchEnd::Done => Ok(()),
            FetchEnd::Refused(reply) => Err(CoreError::ImapRefused(reply)),
            FetchEnd::Closed(reply) => Err(closed_during_fetch(&reply)),
        }
    }
}

/// The error of a session the server closed during a FETCH, which ends the
/// work on that connection.
pub fn closed_during_fetch(reply: &str) -> CoreError {
    CoreError::Imap(format!("server closed the session during FETCH: {reply}"))
}

/// Runs `UID FETCH {uid_set} {query}` and hands each message's reply to
/// `consume`. async-imap's FETCH stream ends at the tagged reply without
/// reading its status, and at a BYE as if the FETCH were done, so a FETCH
/// the server turned down or cut off looked like one that found no more
/// messages (#968). Here a NO, BAD or BYE is an error, and errors reading the
/// replies go through `read_error`. The main actor reconciles unsolicited
/// flags and expunges by itself.
async fn uid_fetch_checked<T>(
    session: &mut async_imap::Session<T>,
    uid_set: &str,
    query: &str,
    read_error: fn(async_imap::error::Error) -> CoreError,
    consume: impl FnMut(u32, &[AttributeValue<'_>]),
) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    uid_fetch_replies(session, uid_set, query, read_error, consume)
        .await?
        .into_result()
}

/// [`uid_fetch_checked`], which returns how a FETCH the server cut short
/// ended. A refusal that asks to wait is an error.
async fn uid_fetch_replies<T>(
    session: &mut async_imap::Session<T>,
    uid_set: &str,
    query: &str,
    read_error: fn(async_imap::error::Error) -> CoreError,
    mut consume: impl FnMut(u32, &[AttributeValue<'_>]),
) -> Result<FetchEnd>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let tag = session
        .run_command(format!("UID FETCH {uid_set} {query}"))
        .await
        .map_err(read_error)?;
    loop {
        let tags = std::slice::from_ref(&tag);
        if let Some((_, end)) = read_fetch_reply(session, tags, read_error, &mut consume).await? {
            return Ok(end);
        }
    }
}

/// Reads one reply to the FETCHes `tags`, and returns which of them ended and
/// how once one did.
async fn read_fetch_reply<T>(
    session: &mut async_imap::Session<T>,
    tags: &[async_imap::imap_proto::RequestId],
    read_error: fn(async_imap::error::Error) -> CoreError,
    consume: &mut impl FnMut(u32, &[AttributeValue<'_>]),
) -> Result<Option<(usize, FetchEnd)>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::{Response, Status};
    let response = session
        .read_response()
        .await
        .map_err(|error| read_error(error.into()))?
        .ok_or_else(|| CoreError::Imap("connection closed before FETCH completed".into()))?;
    match response.parsed() {
        Response::Done {
            tag: received,
            status,
            outcome,
        } => {
            let Some(at) = tags.iter().position(|tag| tag == received) else {
                return Err(CoreError::ImapParse(
                    "unexpected FETCH completion tag".into(),
                ));
            };
            if *status == Status::Ok {
                return Ok(Some((at, FetchEnd::Done)));
            }
            match refusal(ServerReply::from_outcome(*status == Status::Bad, outcome)) {
                CoreError::ImapRefused(reply) => Ok(Some((at, FetchEnd::Refused(reply)))),
                wait => Err(wait),
            }
        }
        Response::Data {
            status: Status::Bye,
            outcome,
        } => {
            let text = outcome.information.as_deref().unwrap_or_default().trim();
            let reply = format!("BYE {text}").trim_end().to_owned();
            Ok(Some((0, FetchEnd::Closed(reply))))
        }
        Response::Fetch(_, attributes) => {
            if let Some(uid) = attributes.iter().find_map(|attr| match attr {
                AttributeValue::Uid(uid) => Some(*uid),
                _ => None,
            }) {
                consume(uid, attributes);
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

async fn fetch_mime_plans_batch_inner(
    session: &mut Session,
    uids: &[u32],
) -> Result<Vec<FetchedMimePlan>> {
    let uid_set = normalized_uid_set(uids)?;
    if uid_set.is_empty() {
        return Ok(Vec::new());
    }
    let requested: std::collections::HashSet<u32> = uids.iter().copied().collect();
    let mut result = std::collections::BTreeMap::<u32, MimePlan>::new();
    let mut unparsed = std::collections::HashSet::new();
    selective_fetch(session, &uid_set, MIME_PLAN_QUERY, |uid, attributes| {
        if requested.contains(&uid) {
            for attribute in attributes {
                match attribute {
                    AttributeValue::BodyStructure(bodystructure) => {
                        result.insert(uid, mime::plan_bodystructure(bodystructure));
                    }
                    AttributeValue::Unknown => {
                        unparsed.insert(uid);
                    }
                    _ => {}
                }
            }
        }
    })
    .await?;
    // imap-proto 0.17 reads an attribute it can't parse, such as a malformed
    // BODYSTRUCTURE, as Unknown instead of failing the response. A missing
    // plan with one of those in its place is that parse failure.
    if unparsed.iter().any(|uid| !result.contains_key(uid)) {
        return Err(unparsed_selective_fetch());
    }
    Ok(result
        .into_iter()
        .map(|(uid, plan)| FetchedMimePlan { uid, plan })
        .collect())
}

/// Fetch only UID + BODYSTRUCTURE for several messages in one metadata
/// command. Results are sorted by UID; vanished UIDs or responses without a
/// BODYSTRUCTURE are absent, and one that can't be parsed is an
/// `ImapParse` error.
pub async fn fetch_mime_plans_batch(
    session: &mut Session,
    uids: &[u32],
) -> Result<Vec<FetchedMimePlan>> {
    with_deadline(
        "UID FETCH MIME plans batch",
        METADATA_TIMEOUT,
        fetch_mime_plans_batch_inner(session, uids),
    )
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedSection {
    pub section: String,
    /// The part's MIME header, returned for `BODY.PEEK[<section>.MIME]`. For
    /// a part that is all of its message's body, it is the Content-Type and
    /// Content-Transfer-Encoding fields of that message's header.
    pub mime_header: Vec<u8>,
    /// The part's still-transfer-encoded content, returned for
    /// `BODY.PEEK[<section>]`, or as its message's TEXT for a part that is
    /// all of the body.
    pub body: Vec<u8>,
}

/// Selectively fetched MIME sections for one UID in a multi-message FETCH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMessageSections {
    pub uid: u32,
    pub sections: Vec<FetchedSection>,
}

/// The fields of a message's header that say how its body is written, the
/// MIME header of a part that is all of the body (RFC 2045 section 3).
const BODY_HEADER_FIELDS: &str = "HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)";

/// The numbers of a section such as `2.1`. Each is a positive number written
/// with digits alone, without a sign or a leading zero, so the section goes
/// into a command as written and as a server names it back.
fn section_numbers(section: &str) -> Result<Vec<u32>> {
    if section.is_empty() {
        return Err(CoreError::Imap("empty IMAP body section".into()));
    }
    section
        .split('.')
        .map(|part| {
            Some(part)
                .filter(|part| {
                    part.bytes().all(|byte| byte.is_ascii_digit()) && !part.starts_with('0')
                })
                .and_then(|part| part.parse::<u32>().ok())
                .ok_or_else(|| CoreError::Imap(format!("invalid IMAP body section: {section}")))
        })
        .collect()
}

/// How one planned part is asked for, and found in the reply.
struct PartRequest {
    /// The part's section in its plan.
    section: String,
    /// The FETCH items for its MIME header and for its content.
    items: [String; 2],
    /// The sections a reply names those by.
    header: async_imap::imap_proto::SectionPath,
    body: async_imap::imap_proto::SectionPath,
}

impl PartRequest {
    /// The section is checked before it can go into a command.
    fn new(part: &PartLocation) -> Result<Self> {
        use async_imap::imap_proto::{MessageSection, SectionPath};
        let section = &part.section;
        let numbers = section_numbers(section)?;
        if !part.whole_body {
            return Ok(Self {
                section: section.clone(),
                items: [
                    format!("BODY.PEEK[{section}.MIME]"),
                    format!("BODY.PEEK[{section}]"),
                ],
                header: SectionPath::Part(numbers.clone(), Some(MessageSection::Mime)),
                body: SectionPath::Part(numbers, None),
            });
        }
        // All of a message's body is its part 1 (RFC 3501 section 6.4.5),
        // `1` for the message fetched and `N.1` for the message part at N,
        // and is read through that message.
        let Some((1, message)) = numbers.split_last() else {
            return Err(CoreError::Imap(format!(
                "invalid IMAP body section for a whole body: {section}"
            )));
        };
        let (items, header, body) = match message {
            [] => (
                [
                    format!("BODY.PEEK[{BODY_HEADER_FIELDS}]"),
                    "BODY.PEEK[TEXT]".to_owned(),
                ],
                SectionPath::Full(MessageSection::Header),
                SectionPath::Full(MessageSection::Text),
            ),
            message => {
                let at = &section[..section.len() - ".1".len()];
                (
                    [
                        format!("BODY.PEEK[{at}.{BODY_HEADER_FIELDS}]"),
                        format!("BODY.PEEK[{at}.TEXT]"),
                    ],
                    SectionPath::Part(message.to_vec(), Some(MessageSection::Header)),
                    SectionPath::Part(message.to_vec(), Some(MessageSection::Text)),
                )
            }
        };
        Ok(Self {
            section: section.clone(),
            items,
            header,
            body,
        })
    }
}

fn section_fetch_query(requests: &[PartRequest]) -> String {
    format!(
        "(UID {})",
        requests
            .iter()
            .flat_map(|request| request.items.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

/// `uids` in any order as one UID set, runs of them as ranges.
pub(crate) fn normalized_uid_set(uids: &[u32]) -> Result<String> {
    if uids.contains(&0) {
        return Err(CoreError::Imap("IMAP UID must be greater than zero".into()));
    }
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    Ok(uid_set(&sorted))
}

/// What one message's reply to a FETCH holds of the section at `path`.
fn section_data<'a>(
    attributes: &'a [AttributeValue<'_>],
    path: &async_imap::imap_proto::SectionPath,
) -> Option<&'a [u8]> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::BodySection {
            section: Some(section),
            data: Some(data),
            ..
        } if section == path => Some(&data[..]),
        _ => None,
    })
}

async fn fetch_sections_batch_inner(
    session: &mut Session,
    uids: &[u32],
    parts: &[PartLocation],
) -> Result<Vec<FetchedMessageSections>> {
    // Validate both interpolated command components before touching the
    // session. UIDs are numeric, sorted, and de-duplicated; sections accept
    // only positive dot-separated integers.
    let requests = parts
        .iter()
        .map(PartRequest::new)
        .collect::<Result<Vec<_>>>()?;
    let uid_set = normalized_uid_set(uids)?;
    if requests.is_empty() || uid_set.is_empty() {
        return Ok(Vec::new());
    }
    let query = section_fetch_query(&requests);
    let requested: std::collections::HashSet<u32> = uids.iter().copied().collect();

    let mut result = std::collections::BTreeMap::<u32, Vec<FetchedSection>>::new();
    selective_fetch(session, &uid_set, &query, |uid, attributes| {
        if !requested.contains(&uid) {
            return;
        }
        let fetched = result.entry(uid).or_default();
        for request in &requests {
            if let Some(body) = section_data(attributes, &request.body) {
                if fetched.iter().any(|item| item.section == request.section) {
                    continue;
                }
                fetched.push(FetchedSection {
                    section: request.section.clone(),
                    mime_header: section_data(attributes, &request.header)
                        .unwrap_or_default()
                        .to_vec(),
                    body: body.to_vec(),
                });
            }
        }
    })
    .await?;
    Ok(result
        .into_iter()
        .map(|(uid, sections)| FetchedMessageSections { uid, sections })
        .collect())
}

/// Fetch the same planned readable MIME sections for several messages in one
/// UID FETCH command. Missing/expunged UIDs are absent from the result.
pub async fn fetch_content_sections_batch(
    session: &mut Session,
    uids: &[u32],
    parts: &[PartLocation],
) -> Result<Vec<FetchedMessageSections>> {
    with_deadline(
        "UID FETCH content sections batch",
        CONTENT_TIMEOUT,
        fetch_sections_batch_inner(session, uids, parts),
    )
    .await
}

/// Fetch only the planned readable MIME sections for one message. Callers
/// should pass `MimePlan::text_parts()`; non-text attachment sections are
/// never added implicitly.
pub async fn fetch_content_sections(
    session: &mut Session,
    uid: u32,
    parts: &[PartLocation],
) -> Result<Vec<FetchedSection>> {
    let mut messages = fetch_content_sections_batch(session, &[uid], parts).await?;
    Ok(messages
        .pop()
        .map(|message| message.sections)
        .unwrap_or_default())
}

/// One attachment or inline section that a FETCH was sent for, whose answer is
/// still to be read with [`read_asked_sections`]. Several can be asked for
/// ahead. Until all are read, the session can't be asked anything else.
pub struct AskedSection<R> {
    uid: u32,
    request: PartRequest,
    tag: async_imap::imap_proto::RequestId,
    /// What was made of its content, once that came.
    pub found: Option<R>,
}

impl<R> AskedSection<R> {
    /// The section is validated as a numeric BODY path before being
    /// interpolated into the IMAP command.
    pub async fn ask<T>(
        session: &mut async_imap::Session<T>,
        uid: u32,
        part: &PartLocation,
    ) -> Result<Self>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let request = PartRequest::new(part)?;
        let uid_set = normalized_uid_set(&[uid])?;
        let query = section_fetch_query(std::slice::from_ref(&request));
        let tag = with_deadline("UID FETCH attachment section", METADATA_TIMEOUT, async {
            let command = format!("UID FETCH {uid_set} {query}");
            let sent = session.run_command(command).await;
            sent.map_err(selective_fetch_error)
        })
        .await?;
        Ok(Self {
            uid,
            request,
            tag,
            found: None,
        })
    }
}

/// Reads answers until one of `asked` is complete, and returns which one that
/// is and how it ended. A server that has several of them at hand may send the
/// content of the next before it completes the first, as Dovecot does.
/// `read` gets the number of the one that content came for, its MIME header
/// and its still-transfer-encoded content where they are in the server's
/// answer, so that a large one isn't in memory twice.
pub async fn read_asked_sections<T, R>(
    session: &mut async_imap::Session<T>,
    asked: &mut [&mut AskedSection<R>],
    mut read: impl FnMut(usize, &[u8], &[u8]) -> R,
) -> (usize, Result<()>)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let tags: Vec<_> = asked.iter().map(|section| section.tag.clone()).collect();
    let mut consume = |answered: u32, attributes: &[AttributeValue<'_>]| {
        for (at, section) in asked.iter_mut().enumerate() {
            if answered == section.uid
                && section.found.is_none()
                && let Some(body) = section_data(attributes, &section.request.body)
            {
                let header = section_data(attributes, &section.request.header).unwrap_or_default();
                section.found = Some(read(at, header, body));
            }
        }
    };
    let ended = with_deadline("UID FETCH attachment section", ATTACHMENT_TIMEOUT, async {
        loop {
            let end = read_fetch_reply(session, &tags, selective_fetch_error, &mut consume);
            if let Some(end) = end.await? {
                return Ok(end);
            }
        }
    });
    match ended.await {
        Ok((at, end)) => (at, end.into_result()),
        Err(error) => (0, Err(error)),
    }
}

/// Fetch flags only, for a UID window (change detection without CONDSTORE).
pub async fn fetch_flags(session: &mut Session, uid_set: &str) -> Result<Vec<(u32, FetchedFlags)>> {
    with_deadline(
        "UID FETCH flags",
        METADATA_TIMEOUT,
        fetch_flags_inner(session, uid_set),
    )
    .await
}

async fn fetch_flags_inner(
    session: &mut Session,
    uid_set: &str,
) -> Result<Vec<(u32, FetchedFlags)>> {
    let mut out = Vec::new();
    uid_fetch_checked(
        session,
        uid_set,
        "(UID FLAGS)",
        command_error,
        |uid, attributes| out.push((uid, fetched_flags(attributes))),
    )
    .await?;
    Ok(out)
}

/// The flags of the messages that changed after a mod-sequence, for servers
/// with CONDSTORE. Another program can have changed any number of them, so
/// they are read a batch at a time, and each answer has its own time. Until
/// all are read, the session can't be asked anything else.
pub struct ChangedFlags {
    /// The FETCH whose answers are still to be read.
    reading: Option<async_imap::imap_proto::RequestId>,
}

impl ChangedFlags {
    pub async fn ask<T>(
        session: &mut async_imap::Session<T>,
        uid_set: &str,
        since: i64,
    ) -> Result<Self>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let query = format!("UID FETCH {uid_set} (UID FLAGS) (CHANGEDSINCE {since})");
        let tag = with_deadline("UID FETCH changes", METADATA_TIMEOUT, async {
            session.run_command(query).await.map_err(command_error)
        })
        .await?;
        Ok(Self { reading: Some(tag) })
    }

    /// The next of them, as many as `most`. Fewer are the last.
    pub async fn next<T>(
        &mut self,
        session: &mut async_imap::Session<T>,
        most: usize,
    ) -> Result<Vec<(u32, FetchedFlags)>>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mut batch = Vec::new();
        while batch.len() < most
            && let Some(tag) = &self.reading
        {
            let end = with_deadline(
                "UID FETCH changes",
                METADATA_TIMEOUT,
                read_fetch_reply(
                    session,
                    std::slice::from_ref(tag),
                    command_error,
                    &mut |uid: u32, attributes: &[AttributeValue<'_>]| {
                        // A report of something else has no flags to go by.
                        let is_flags = |attribute: &AttributeValue<'_>| {
                            matches!(attribute, AttributeValue::Flags(_))
                        };
                        if attributes.iter().any(is_flags) {
                            batch.push((uid, fetched_flags(attributes)));
                        }
                    },
                ),
            )
            .await?;
            if let Some((_, end)) = end {
                self.reading = None;
                end.into_result()?;
            }
        }
        Ok(batch)
    }
}

/// When the server got each message of `uid_set`, in milliseconds.
pub async fn fetch_internal_dates(
    session: &mut Session,
    uid_set: &str,
) -> Result<Vec<(u32, Option<i64>)>> {
    with_deadline("UID FETCH dates", METADATA_TIMEOUT, async {
        let mut out = Vec::new();
        uid_fetch_checked(
            session,
            uid_set,
            "(UID INTERNALDATE)",
            command_error,
            |uid, attributes| out.push((uid, fetched_internal_date_ms(attributes))),
        )
        .await?;
        Ok(out)
    })
    .await
}

/// Whether a message the server says is `size` bytes, its RFC822.SIZE at
/// header sync, is larger than this app keeps (`MAX_CACHED_MESSAGE_BYTES`).
/// [`fetch_full`] has the whole message in memory before its length can be
/// checked, so such a message isn't fetched.
pub(crate) fn too_large_to_fetch(size: i64) -> bool {
    usize::try_from(size).map_or(true, |size| size > crate::MAX_CACHED_MESSAGE_BYTES)
}

/// Full raw RFC 5322 bytes of one message.
pub async fn fetch_full(session: &mut Session, uid: u32) -> Result<Option<Vec<u8>>> {
    with_deadline(
        "UID FETCH message",
        CONTENT_TIMEOUT,
        fetch_full_inner(session, uid),
    )
    .await
}

async fn fetch_full_inner(session: &mut Session, uid: u32) -> Result<Option<Vec<u8>>> {
    let mut body = None;
    uid_fetch_checked(
        session,
        &uid.to_string(),
        "(UID BODY.PEEK[])",
        command_error,
        |_, attributes| {
            if let Some(found) = fetched_body(attributes) {
                body = Some(found.to_vec());
            }
        },
    )
    .await?;
    Ok(body)
}

/// Full raw bytes for a whole UID set in a single FETCH round-trip, returned as
/// (uid, bytes) pairs. Backfill fetches bodies in bulk this way: one command
/// for a chunk of messages instead of one round-trip per message.
pub async fn fetch_full_batch(session: &mut Session, uid_set: &str) -> Result<Vec<(u32, Vec<u8>)>> {
    with_deadline(
        "UID FETCH message batch",
        CONTENT_TIMEOUT,
        fetch_full_batch_inner(session, uid_set),
    )
    .await
}

async fn fetch_full_batch_inner(
    session: &mut Session,
    uid_set: &str,
) -> Result<Vec<(u32, Vec<u8>)>> {
    let mut out = Vec::new();
    uid_fetch_checked(
        session,
        uid_set,
        "(UID BODY.PEEK[])",
        command_error,
        |uid, attributes| {
            if let Some(body) = fetched_body(attributes) {
                out.push((uid, body.to_vec()));
            }
        },
    )
    .await?;
    Ok(out)
}

/// All UIDs currently in the selected folder, including `\\Deleted` messages.
pub async fn uid_search_all(session: &mut Session) -> Result<Vec<u32>> {
    with_deadline(
        "UID SEARCH ALL",
        METADATA_TIMEOUT,
        uid_search_all_inner(session),
    )
    .await
}

async fn uid_search_all_inner(session: &mut Session) -> Result<Vec<u32>> {
    uid_search_checked(session, "ALL").await
}

/// UIDs of the selected folder's messages that `criteria` match, newest
/// first. The criteria come from a search's translation, with any
/// `CHARSET` in front. Their literals go as `literals` says the server
/// takes them.
pub async fn uid_search_matching(
    session: &mut Session,
    criteria: &str,
    literals: Literals,
) -> Result<Vec<u32>> {
    with_deadline("UID SEARCH", METADATA_TIMEOUT, async {
        let mut uids = uid_search_with_literals(session, criteria, literals).await?;
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.dedup();
        Ok(uids)
    })
    .await
}

/// How a server takes the literals a client sends (RFC 7888): each only
/// once the server asks for it, or some or all without waiting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Literals {
    /// Each literal waits for the server's continuation request.
    #[default]
    Synchronizing,
    /// LITERAL-, or IMAP4rev2: literals of up to 4096 bytes don't wait.
    UpTo4096,
    /// LITERAL+: no literal waits.
    Any,
}

impl Literals {
    fn offered(caps: &async_imap::types::Capabilities) -> Self {
        // IMAP4rev2 takes LITERAL-'s literals (RFC 9051, section 4.3), but
        // a server that also speaks IMAP4rev1 speaks only that until ENABLE
        // IMAP4rev2, so it must name the extension.
        if caps.has_str("LITERAL+") {
            Literals::Any
        } else if caps.has_str("LITERAL-")
            || (caps.has_str("IMAP4rev2") && !caps.has_str("IMAP4rev1"))
        {
            Literals::UpTo4096
        } else {
            Literals::Synchronizing
        }
    }

    fn waits(self, size: usize) -> bool {
        match self {
            Literals::Synchronizing => true,
            Literals::UpTo4096 => size > 4096,
            Literals::Any => false,
        }
    }
}

/// The pieces `command` goes in, each followed by a CRLF, and whether a
/// literal goes without waiting. A literal waits for the server's
/// continuation request before its bytes go (RFC 3501, section 4.3), so a
/// piece ends with its `{N}`. One the server takes without waiting, as
/// `literals` says, is marked `{N+}` instead and its piece goes on (RFC
/// 7888). `None` if a line break in `command` doesn't end a literal's `{N}`.
fn literal_pieces(command: &str, literals: Literals) -> Option<(Vec<String>, bool)> {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut unwaited = false;
    let mut rest = command;
    while let Some((line, after)) = rest.split_once("\r\n") {
        let (head, size) = line.strip_suffix('}')?.rsplit_once('{')?;
        if line.contains(['\r', '\n'])
            || size.is_empty()
            || !size.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let length = size.parse::<usize>().ok()?;
        if !after.is_char_boundary(length) {
            return None;
        }
        let (bytes, tail) = after.split_at(length);
        if literals.waits(length) {
            piece.push_str(line);
            pieces.push(std::mem::take(&mut piece));
        } else {
            piece.push_str(&format!("{head}{{{size}+}}\r\n"));
            unwaited = true;
        }
        piece.push_str(bytes);
        rest = tail;
    }
    if rest.contains(['\r', '\n']) {
        return None;
    }
    piece.push_str(rest);
    pieces.push(piece);
    Some((pieces, unwaited))
}

/// The UIDs `UID SEARCH {criteria}` finds, in order and each once.
/// async-imap's `uid_search` stops at the tagged reply without reading its
/// status, so a server that turned a search down looked like one that found
/// nothing, and a sync took the folder for emptied on the server (#939).
/// Here a NO or BAD is an error.
async fn uid_search_checked<T>(
    session: &mut async_imap::Session<T>,
    criteria: &str,
) -> Result<Vec<u32>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    uid_search_noting(session, criteria, &mut Unasked::default()).await
}

/// As [`uid_search_checked`], with what the server said unasked meanwhile
/// added to `unasked`.
async fn uid_search_noting<T>(
    session: &mut async_imap::Session<T>,
    criteria: &str,
    unasked: &mut Unasked,
) -> Result<Vec<u32>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut uids = uid_search_reading(session, criteria, Literals::Synchronizing, unasked).await?;
    uids.sort_unstable();
    uids.dedup();
    Ok(uids)
}

/// The UIDs `UID SEARCH {criteria}` finds, its literals sent as `literals`
/// says. Read here rather than through async-imap's `uid_search`, which
/// sends a command as one line and so can't wait for a continuation, and
/// reads a refusal as a search that found nothing.
async fn uid_search_with_literals<T>(
    session: &mut async_imap::Session<T>,
    criteria: &str,
    literals: Literals,
) -> Result<Vec<u32>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    uid_search_reading(session, criteria, literals, &mut Unasked::default()).await
}

/// As [`uid_search_with_literals`], with what the server said unasked
/// meanwhile added to `unasked`.
async fn uid_search_reading<T>(
    session: &mut async_imap::Session<T>,
    criteria: &str,
    literals: Literals,
    unasked: &mut Unasked,
) -> Result<Vec<u32>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::{MailboxDatum, Response, Status};
    use tokio::io::AsyncWriteExt;

    let lost =
        |error: std::io::Error| CoreError::Imap(format!("UID SEARCH connection failed: {error}"));
    let (pieces, unwaited) = literal_pieces(&format!("UID SEARCH {criteria}"), literals)
        .ok_or_else(|| CoreError::Imap("invalid search criteria".into()))?;
    let mut pieces = pieces.into_iter();
    let first = pieces.next().unwrap_or_default();
    let tag = session.run_command(first).await.map_err(command_error)?;
    let mut uids = Vec::new();
    loop {
        let response = session
            .read_response()
            .await
            .map_err(lost)?
            .ok_or_else(|| CoreError::Imap("connection closed during UID SEARCH".into()))?;
        match response.parsed() {
            Response::Continue(_) => {
                let Some(piece) = pieces.next() else {
                    return Err(CoreError::Imap(
                        "unexpected UID SEARCH continuation; connection must close".into(),
                    ));
                };
                let stream = session.as_mut();
                stream.write_all(piece.as_bytes()).await.map_err(lost)?;
                stream.write_all(b"\r\n").await.map_err(lost)?;
                stream.flush().await.map_err(lost)?;
            }
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                // A refusal ends the command where it is: the pieces left
                // must not go, or the server would read them as commands.
                if *status != Status::Ok {
                    let reply = ServerReply::from_outcome(*status == Status::Bad, outcome);
                    // A BAD means the server couldn't parse the command,
                    // and one that stops short of a literal sent without
                    // waiting reads that literal as a command of its own,
                    // out of step from there on. A NO means it understood
                    // the command.
                    if reply.bad && unwaited {
                        return Err(CoreError::Imap(format!(
                            "UID SEARCH refused ({reply}); connection must close"
                        )));
                    }
                    return Err(refusal(reply));
                }
                if pieces.next().is_some() {
                    return Err(CoreError::Imap(
                        "UID SEARCH completed before its literals were sent".into(),
                    ));
                }
                return Ok(uids);
            }
            Response::MailboxData(MailboxDatum::Search(found)) => uids.extend_from_slice(found),
            Response::Done { .. } => {
                return Err(CoreError::Imap(
                    "unexpected UID SEARCH response; connection must close".into(),
                ));
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => {
                return Err(CoreError::Imap("server closed UID SEARCH session".into()));
            }
            // Flags and expunges are reconciled by the sync actor.
            other => unasked.note(other),
        }
    }
}

/// UIDs visible in the selected folder, excluding messages awaiting expunge.
pub async fn uid_search_undeleted(session: &mut Session) -> Result<Vec<u32>> {
    with_deadline(
        "UID SEARCH UNDELETED",
        METADATA_TIMEOUT,
        uid_search_checked(session, "UNDELETED"),
    )
    .await
}

/// Find messages by one RFC 5322 header in the selected mailbox. This is used
/// to make retrying Sent-folder APPEND idempotent after a connection loss.
pub async fn uid_search_header(
    session: &mut Session,
    header: &str,
    value: &str,
) -> Result<Vec<u32>> {
    if header.is_empty()
        || !header
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || value.len() > 998
        || value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0))
    {
        return Err(CoreError::Imap("invalid header search criterion".into()));
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    let query = format!("HEADER {header} \"{escaped}\"");
    with_deadline("UID SEARCH header", METADATA_TIMEOUT, async move {
        uid_search_checked(session, &query).await
    })
    .await
}

/// Undeleted UIDs greater than `last_seen` in the currently selected mailbox.
///
/// `UIDNEXT` is only a prediction in IMAP4rev1 and older/quirky servers may
/// omit it from SELECT entirely. SEARCH is the interoperable source of truth
/// for incremental discovery. Keep the client-side filter even though the
/// criterion contains the same lower bound: IMAP's `n:*` range reverses when
/// `n` is above the mailbox's highest UID and can therefore return that older
/// highest UID.
pub async fn uid_search_after(session: &mut Session, last_seen: u32) -> Result<Vec<u32>> {
    uid_search_after_noting(session, last_seen, &mut Unasked::default()).await
}

/// As [`uid_search_after`], with what the server said unasked meanwhile
/// added to `unasked`.
pub async fn uid_search_after_noting(
    session: &mut Session,
    last_seen: u32,
    unasked: &mut Unasked,
) -> Result<Vec<u32>> {
    if last_seen == u32::MAX {
        return Ok(Vec::new());
    }
    with_deadline(
        "UID SEARCH newer messages",
        METADATA_TIMEOUT,
        uid_search_after_inner(session, last_seen, unasked),
    )
    .await
}

async fn uid_search_after_inner(
    session: &mut Session,
    last_seen: u32,
    unasked: &mut Unasked,
) -> Result<Vec<u32>> {
    let query = format!("UID {}:* UNDELETED", last_seen + 1);
    let mut uids = uid_search_noting(session, &query, unasked).await?;
    uids.retain(|uid| *uid > last_seen);
    Ok(uids)
}

/// The UIDs from `lo` to `hi` of messages not marked deleted.
pub async fn uid_search_between(session: &mut Session, lo: u32, hi: u32) -> Result<Vec<u32>> {
    with_deadline("UID SEARCH range", METADATA_TIMEOUT, async {
        let mut uids = uid_search_checked(session, &format!("UID {lo}:{hi} UNDELETED")).await?;
        uids.retain(|uid| (lo..=hi).contains(uid));
        Ok(uids)
    })
    .await
}

pub async fn uid_search_since(session: &mut Session, date: chrono::NaiveDate) -> Result<Vec<u32>> {
    with_deadline(
        "UID SEARCH SINCE",
        METADATA_TIMEOUT,
        uid_search_since_inner(session, date),
    )
    .await
}

async fn uid_search_since_inner(
    session: &mut Session,
    date: chrono::NaiveDate,
) -> Result<Vec<u32>> {
    // IMAP date format: 1-Jan-2024
    let q = format!("SINCE {} UNDELETED", date.format("%-d-%b-%Y"));
    uid_search_checked(session, &q).await
}

pub async fn store_flag(session: &mut Session, uid: u32, flag: &str, add: bool) -> Result<()> {
    with_deadline(
        "UID STORE",
        METADATA_TIMEOUT,
        store_flag_inner(session, uid, flag, add),
    )
    .await
}

async fn store_flag_inner(session: &mut Session, uid: u32, flag: &str, add: bool) -> Result<()> {
    store_flag_set_inner(session, &uid.to_string(), flag, add).await?;
    Ok(())
}

/// UIDs per command when a server turns down one command for the whole
/// mailbox, such as for a message limit (RFC 9738).
const MARK_SEEN_WINDOW: u32 = 10_000;

/// Mark every message of the selected mailbox up to UID `through` seen
/// (#234). One command does it. A server that turns that down gets windows
/// of [`MARK_SEEN_WINDOW`] UIDs from the newest down: a window that wide
/// holds at most that many messages. A server with CONDSTORE may report each
/// message it marks, some 60 bytes each, which on a slow line takes longer
/// than any one answer may: the time counts anew from each report.
pub async fn mark_seen_through(session: &mut Session, through: u32) -> Result<()> {
    let limit = Some(CONTENT_TIMEOUT);
    let whole = store_flags_reading(session, &format!("1:{through}"), "\\Seen", true, limit).await;
    match whole {
        Err(CoreError::ImapRefused(reply)) if through > MARK_SEEN_WINDOW => {
            tracing::info!(%reply, "marking a mailbox read in windows");
            let mut high = through;
            while high > 0 {
                let low = high.saturating_sub(MARK_SEEN_WINDOW - 1).max(1);
                let window = format!("{low}:{high}");
                store_flags_reading(session, &window, "\\Seen", true, limit).await?;
                high = low - 1;
            }
            Ok(())
        }
        other => other.map(|_| ()),
    }
}

async fn store_flag_set_inner<T>(
    session: &mut async_imap::Session<T>,
    uid_set: &str,
    flag: &str,
    add: bool,
) -> Result<bool>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    store_flags_reading(session, uid_set, flag, add, None).await
}

/// Whether `response` tells the flags of a message that `asked` doesn't name.
/// A server that counts mod-sequences sends the new one of each message that a
/// command changed, without its flags if the command wants none (RFC 7162
/// section 3.1.3).
fn tells_of_others(
    response: &async_imap::imap_proto::Response<'_>,
    asked: impl Fn(u32) -> bool,
) -> bool {
    use async_imap::imap_proto::{AttributeValue, Response};
    let Response::Fetch(_, attributes) = response else {
        return false;
    };
    let flags = |attribute: &AttributeValue<'_>| matches!(attribute, AttributeValue::Flags(_));
    let named = |attribute: &AttributeValue<'_>| matches!(attribute, AttributeValue::Uid(uid) if asked(*uid));
    attributes.iter().any(flags) && !attributes.iter().any(named)
}

/// Whether `uid` is in `uid_set`, as this module writes them.
fn is_in(uid_set: &str, uid: u32) -> bool {
    uid_set.split(',').any(|range| {
        let (first, last) = range.split_once(':').unwrap_or((range, range));
        let last = last.parse().unwrap_or(u32::MAX);
        first.parse().is_ok_and(|first: u32| first <= uid) && uid <= last
    })
}

/// Sets or clears a flag, and returns whether the server told of the flags of
/// other messages meanwhile. What else it reports of messages is read and
/// dropped: async-imap would put the first hundred aside, which nothing
/// reads. The command and every answer have the time `each`, if there is a
/// limit.
async fn store_flags_reading<T>(
    session: &mut async_imap::Session<T>,
    uid_set: &str,
    flag: &str,
    add: bool,
    each: Option<Duration>,
) -> Result<bool>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::{Response, Status};
    let op = if add {
        "+FLAGS.SILENT"
    } else {
        "-FLAGS.SILENT"
    };
    let command = format!("UID STORE {uid_set} {op} ({flag})");
    let mut others = false;
    let tag = within("UID STORE", each, async {
        session.run_command(command).await.map_err(command_error)
    })
    .await?;
    loop {
        let answer = within("UID STORE", each, async {
            session
                .read_response()
                .await
                .map_err(|error| command_error(error.into()))?
                .ok_or_else(|| CoreError::Imap("connection closed during UID STORE".into()))
        })
        .await?;
        match answer.parsed() {
            // The command's own status says whether the server made the change.
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                if *status == Status::Ok {
                    return Ok(others);
                }
                let reply = ServerReply::from_outcome(*status == Status::Bad, outcome);
                return Err(refusal(reply));
            }
            Response::Done { .. } => {
                return Err(CoreError::ImapParse(
                    "unexpected STORE completion tag".into(),
                ));
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(CoreError::Imap("server closed UID STORE session".into())),
            response => others |= tells_of_others(response, |uid| is_in(uid_set, uid)),
        }
    }
}

/// Why a move or deletion failed that a server said OK to without doing it.
pub const KEPT: &str = "The server said OK, but the message is still in the mailbox";

/// Move one UID without guessing at unsupported server extensions.
///
/// RFC 6851 only permits `UID MOVE` when `MOVE` is advertised. Legacy IMAP
/// servers use COPY + \Deleted instead. Prefer UID EXPUNGE for that fallback,
/// if COPYUID shows that there is a copy. Otherwise leave the source marked
/// \Deleted. So it stays without UIDPLUS too, because mailbox-wide EXPUNGE
/// could remove another client's deleted mail.
pub async fn uid_move(
    session: &mut Session,
    server: ServerCapabilities,
    uid: u32,
    target: &str,
) -> Result<()> {
    with_deadline(
        "UID MOVE",
        METADATA_TIMEOUT,
        uid_move_inner(session, server, uid, target),
    )
    .await
}

async fn uid_move_inner<T>(
    session: &mut async_imap::Session<T>,
    server: ServerCapabilities,
    uid: u32,
    target: &str,
) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    if uid == 0 {
        return Err(CoreError::Imap("IMAP UID must be greater than zero".into()));
    }

    if server.moves {
        // A failed RFC 6851 MOVE may already have moved this UID. Falling back
        // after such a failure can duplicate the message, so propagate it and
        // let the durable action reconcile before retrying.
        return session
            .uid_mv(uid.to_string(), target)
            .await
            .map_err(command_error);
    }

    let copied = bulk::transfer(session, "UID COPY", &[uid], target).await?;
    if let Some(refused) = copied.refused {
        return Err(refused);
    }
    store_flag_set_inner(session, &uid.to_string(), "\\Deleted", true).await?;

    if server.uidplus && copied.uids.contains_key(&uid) {
        // The copy is in place by now, so a move tried again would copy it
        // twice. A refused expunge leaves the source marked deleted, as a
        // server without UIDPLUS does.
        match uid_expunge_checked(session, uid).await {
            Ok(()) => {}
            Err(error @ (CoreError::ImapRefused(_) | CoreError::RateLimited { .. })) => {
                tracing::warn!(uid, %error, "move left the source marked deleted");
            }
            Err(error) => return Err(error),
        }
    }
    // Some servers say OK to what they didn't do.
    match bulk::fetch_kept(session, &[uid]).await?.get(&uid) {
        Some(false) => Err(CoreError::ImapRefused(KEPT.into())),
        Some(true) => {
            tracing::debug!(uid, "legacy IMAP move left the source marked deleted");
            Ok(())
        }
        None => Ok(()),
    }
}

/// UIDPLUS receipt; a UID is meaningful only within this UIDVALIDITY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendReceipt {
    pub uid_validity: u32,
    pub uid: u32,
}

pub async fn append(session: &mut Session, folder: &str, raw: &[u8], seen: bool) -> Result<()> {
    append_with_receipt(session, folder, raw, seen)
        .await
        .map(|_| ())
}

pub async fn append_with_receipt(
    session: &mut Session,
    folder: &str,
    raw: &[u8],
    seen: bool,
) -> Result<Option<AppendReceipt>> {
    let flags = if seen { " (\\Seen)" } else { "" };
    with_deadline(
        "APPEND",
        CONTENT_TIMEOUT,
        append_inner(session, folder, raw, flags, ""),
    )
    .await
}

/// How [`append_message`] files a message.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppendOptions {
    pub seen: bool,
    pub flagged: bool,
    /// `$MDNSent`: a read receipt the message asks for is answered.
    pub mdn_sent: bool,
    /// The message's internal date, instead of the time it is appended.
    pub internal_date: Option<chrono::DateTime<chrono::Utc>>,
}

/// Append a message with its flags and date, such as one copied from
/// elsewhere. A large message gets time to upload at 64 KiB/s.
pub async fn append_message(
    session: &mut Session,
    folder: &str,
    raw: &[u8],
    options: AppendOptions,
) -> Result<Option<AppendReceipt>> {
    let mut flags = Vec::new();
    if options.seen {
        flags.push("\\Seen");
    }
    if options.flagged {
        flags.push("\\Flagged");
    }
    if options.mdn_sent {
        flags.push(MDN_SENT);
    }
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" ({})", flags.join(" "))
    };
    let date = options
        .internal_date
        .map(|date| format!(" \"{}\"", date.format("%d-%b-%Y %H:%M:%S %z")))
        .unwrap_or_default();
    let deadline = CONTENT_TIMEOUT.max(Duration::from_secs(raw.len() as u64 / (64 * 1024)));
    with_deadline(
        "APPEND",
        deadline,
        append_inner(session, folder, raw, &flags, &date),
    )
    .await
}

async fn append_inner(
    session: &mut Session,
    folder: &str,
    raw: &[u8],
    flags: &str,
    date: &str,
) -> Result<Option<AppendReceipt>> {
    use async_imap::imap_proto::rfc4315::UidSetMember;
    use async_imap::imap_proto::{Response, ResponseCode, Status};
    use tokio::io::AsyncWriteExt;

    if folder.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err(CoreError::Imap("invalid APPEND mailbox".into()));
    }
    let folder = folder.replace('\\', "\\\\").replace('"', "\\\"");
    let tag = session
        .run_command(format!(
            "APPEND \"{folder}\"{flags}{date} {{{}}}",
            raw.len()
        ))
        .await
        .map_err(|e| CoreError::Imap(format!("APPEND connection failed: {e}")))?;
    let mut sent_literal = false;
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|e| CoreError::Imap(format!("APPEND connection failed: {e}")))?
            .ok_or_else(|| CoreError::Imap("connection closed before APPEND completed".into()))?;
        match response.parsed() {
            Response::Continue(_) if !sent_literal => {
                let stream = session.as_mut();
                stream
                    .write_all(raw)
                    .await
                    .map_err(|e| CoreError::Imap(format!("APPEND connection failed: {e}")))?;
                stream
                    .write_all(b"\r\n")
                    .await
                    .map_err(|e| CoreError::Imap(format!("APPEND connection failed: {e}")))?;
                stream
                    .flush()
                    .await
                    .map_err(|e| CoreError::Imap(format!("APPEND connection failed: {e}")))?;
                sent_literal = true;
            }
            Response::Done {
                tag: received,
                status,
                outcome,
            } if *received == tag => {
                if *status != Status::Ok {
                    return Err(refusal(ServerReply::from_outcome(
                        *status == Status::Bad,
                        outcome,
                    )));
                }
                if !sent_literal {
                    return Err(CoreError::Imap(
                        "APPEND completed before literal was sent".into(),
                    ));
                }
                return Ok(match &outcome.code {
                    Some(ResponseCode::AppendUid(validity, uids)) if *validity > 0 => {
                        match uids.as_slice() {
                            [UidSetMember::Uid(uid)] if *uid > 0 => Some(AppendReceipt {
                                uid_validity: *validity,
                                uid: *uid,
                            }),
                            _ => None,
                        }
                    }
                    _ => None,
                });
            }
            Response::Done { .. } | Response::Continue(_) => {
                return Err(CoreError::Imap(
                    "unexpected APPEND response; connection must close".into(),
                ));
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => {
                return Err(CoreError::Imap("server closed APPEND session".into()));
            }
            // Flags and expunges are reconciled by the sync actor.
            _ => {}
        }
    }
}

pub async fn create_folder(session: &mut Session, name: &str) -> Result<()> {
    with_deadline(
        "CREATE",
        METADATA_TIMEOUT,
        create_folder_inner(session, name),
    )
    .await
}

pub async fn rename_folder(session: &mut Session, from: &str, to: &str) -> Result<()> {
    with_deadline("RENAME", METADATA_TIMEOUT, async {
        session.rename(from, to).await.map_err(command_error)
    })
    .await
}

pub async fn delete_folder(session: &mut Session, name: &str) -> Result<()> {
    with_deadline("DELETE", METADATA_TIMEOUT, async {
        session.delete(name).await.map_err(command_error)
    })
    .await
}

async fn create_folder_inner(session: &mut Session, name: &str) -> Result<()> {
    session.create(name).await.map_err(command_error)
}

/// Expunge all \Deleted messages in the selected folder.
pub async fn expunge_all(session: &mut Session) -> Result<()> {
    with_deadline("EXPUNGE", METADATA_TIMEOUT, expunge_all_inner(session)).await
}

/// How the refusal to delete one message for good starts, on a server without
/// UIDPLUS.
pub(crate) const NO_SAFE_DELETION: &str =
    "this IMAP server does not support safe permanent deletion";

pub(crate) fn no_safe_deletion() -> CoreError {
    CoreError::Imap(format!(
        "{NO_SAFE_DELETION} of individual messages (UIDPLUS)"
    ))
}

/// Expunge only the selected UID. A mailbox-wide EXPUNGE could also erase
/// messages another client has marked deleted, so UIDPLUS is required.
pub async fn uid_delete_permanently(session: &mut Session, uid: u32) -> Result<()> {
    with_deadline("UID EXPUNGE", METADATA_TIMEOUT, async {
        if uid == 0 {
            return Err(CoreError::Imap("IMAP UID must be greater than zero".into()));
        }
        let capabilities = session.capabilities().await.map_err(command_error)?;
        if !capabilities.has_str("UIDPLUS") {
            return Err(no_safe_deletion());
        }
        store_flag_inner(session, uid, "\\Deleted", true).await?;
        uid_expunge_checked(session, uid).await
    })
    .await
}

/// Expunges the UID set `uids` from the selected folder. async-imap's expunge
/// streams end at the tagged reply without reading its status, so one the
/// server turned down looked done (#968). Here a NO or BAD is an error.
async fn uid_expunge_checked<T>(
    session: &mut async_imap::Session<T>,
    uids: impl std::fmt::Display,
) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    session
        .run_command_and_check_ok(format!("UID EXPUNGE {uids}"))
        .await
        .map_err(command_error)
}

/// Empty the selected Trash mailbox. Mailbox-wide EXPUNGE is appropriate here
/// because the user explicitly chose to remove every message in that mailbox.
pub async fn empty_selected_trash(session: &mut Session) -> Result<()> {
    if uid_search_all(session).await?.is_empty() {
        return Ok(());
    }
    // It may be reported message by message, as in `mark_seen_through`.
    store_flags_reading(session, "1:*", "\\Deleted", true, Some(METADATA_TIMEOUT)).await?;
    with_deadline("EXPUNGE", METADATA_TIMEOUT, expunge_all_inner(session)).await
}

async fn expunge_all_inner<T>(session: &mut async_imap::Session<T>) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    // Read to its tagged reply, as `uid_expunge_checked` is.
    session
        .run_command_and_check_ok("EXPUNGE")
        .await
        .map_err(command_error)
}

pub async fn noop(session: &mut Session) -> Result<()> {
    with_deadline("NOOP", METADATA_TIMEOUT, noop_inner(session)).await
}

/// Whether the connection still works, after the network came back: a server
/// answers within [`ANSWER_TIMEOUT`], and a dead connection shows it soon.
pub async fn answers(session: &mut Session) -> Result<()> {
    with_deadline("NOOP", ANSWER_TIMEOUT, noop_inner(session)).await
}

async fn noop_inner(session: &mut Session) -> Result<()> {
    session.noop().await.map_err(command_error)
}

/// Ends the connection without a LOGOUT, for one whose answers can't be read
/// any more. Some servers take no other connection before this one is gone.
pub async fn hang_up(session: &mut Session) {
    use tokio::io::AsyncWriteExt;
    let ends = session.get_mut().shutdown();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ends).await;
}

pub async fn logout(mut session: Session) {
    // Logout is best-effort cleanup; a broken server must not hold actor
    // shutdown or reconnect hostage indefinitely.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), session.logout()).await;
}

/// Whether the server advertises the IDLE extension (RFC 2177). Issues a
/// CAPABILITY command; callers cache the result for the connection's lifetime.
/// What a server offers that syncing uses, read once per connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerCapabilities {
    /// IDLE (RFC 2177): the server pushes changes to the selected mailbox.
    pub idle: bool,
    /// The STATUS return option of LIST (RFC 5819): one command reports the
    /// STATUS of every mailbox.
    pub list_status: bool,
    /// Which literals the server takes without waiting (RFC 7888).
    pub literals: Literals,
    /// MOVE (RFC 6851): one command moves messages.
    pub moves: bool,
    /// UIDPLUS (RFC 4315): expunges the messages a command names, and no
    /// others.
    pub uidplus: bool,
    /// CONDSTORE (RFC 7162): STATUS reports a number that rises with every
    /// change to a mailbox, its flags included.
    pub condstore: bool,
    pub limits: CommandLimits,
}

pub async fn capabilities(session: &mut Session) -> Result<ServerCapabilities> {
    with_deadline("CAPABILITY", METADATA_TIMEOUT, capabilities_inner(session)).await
}

async fn capabilities_inner(session: &mut Session) -> Result<ServerCapabilities> {
    let caps = session.capabilities().await.map_err(command_error)?;
    Ok(ServerCapabilities::of(&caps))
}

impl ServerCapabilities {
    fn of(caps: &async_imap::types::Capabilities) -> Self {
        // IMAP4rev2 includes these, but a server that also speaks IMAP4rev1
        // enables only the IMAP4rev1 base until ENABLE IMAP4rev2 (RFC 9051,
        // section 6.1.1), so it must name the extensions.
        let has = |extension: &str| {
            caps.has_str(extension) || (caps.has_str("IMAP4rev2") && !caps.has_str("IMAP4rev1"))
        };
        Self {
            idle: caps.has_str("IDLE"),
            list_status: has("LIST-STATUS"),
            literals: Literals::offered(caps),
            moves: has("MOVE"),
            uidplus: has("UIDPLUS"),
            // IMAP4rev2 doesn't include it, and QRESYNC implies it.
            condstore: caps.has_str("CONDSTORE") || caps.has_str("QRESYNC"),
            limits: CommandLimits::offered(caps),
        }
    }
}

/// A mailbox's STATUS: what tells whether mail arrived, left or was read
/// elsewhere since the client last looked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailboxStatus {
    pub messages: u32,
    pub uid_next: Option<u32>,
    pub unseen: Option<u32>,
    pub uid_validity: Option<u32>,
    /// The highest mod-sequence, if the server was asked for it and keeps
    /// them for this mailbox.
    pub mod_sequence: Option<i64>,
}

/// What STATUS asks for, with the mod-sequence only when `numbered`. That
/// question makes the server count the session as one that knows CONDSTORE
/// (RFC 7162 section 3.1): from then on it reports each message a STORE
/// changes, `.SILENT` or not.
const fn status_items(numbered: bool) -> &'static str {
    if numbered {
        "(MESSAGES UIDNEXT UNSEEN UIDVALIDITY HIGHESTMODSEQ)"
    } else {
        "(MESSAGES UIDNEXT UNSEEN UIDVALIDITY)"
    }
}

/// 0 is for a mailbox without mod-sequences (RFC 7162 section 3.1.2.1), and
/// none is over 63 bits.
fn mod_sequence(reported: u64) -> Option<i64> {
    i64::try_from(reported).ok().filter(|number| *number > 0)
}

fn mailbox_status(attributes: &[async_imap::imap_proto::StatusAttribute]) -> MailboxStatus {
    use async_imap::imap_proto::StatusAttribute;
    let mut status = MailboxStatus::default();
    for attribute in attributes {
        match attribute {
            StatusAttribute::Messages(messages) => status.messages = *messages,
            StatusAttribute::UidNext(uid_next) => status.uid_next = Some(*uid_next),
            StatusAttribute::Unseen(unseen) => status.unseen = Some(*unseen),
            StatusAttribute::UidValidity(uid_validity) => status.uid_validity = Some(*uid_validity),
            StatusAttribute::HighestModSeq(number) => status.mod_sequence = mod_sequence(*number),
            _ => {}
        }
    }
    status
}

/// The STATUS of one mailbox. RFC 9051 asks clients not to use it on the
/// selected mailbox, whose changes the server reports on its own. `numbered`
/// is for servers with CONDSTORE.
pub async fn status(session: &mut Session, folder: &str, numbered: bool) -> Result<MailboxStatus> {
    with_deadline("STATUS", METADATA_TIMEOUT, async {
        let mailbox = session
            .status(folder, status_items(numbered))
            .await
            .map_err(command_error)?;
        Ok(MailboxStatus {
            messages: mailbox.exists,
            uid_next: mailbox.uid_next,
            unseen: mailbox.unseen,
            uid_validity: mailbox.uid_validity,
            mod_sequence: mailbox.highest_modseq.and_then(mod_sequence),
        })
    })
    .await
}

/// RFC 7162 section 4 asks clients to keep a command line near 8192 octets
/// and split longer requests; this leaves room for the rest of LIST-STATUS.
const LIST_PATTERNS_MAX: usize = 8000;

/// The STATUS of every mailbox, or of just `mailboxes`, by mailbox name as
/// LIST names it: one LIST-STATUS command for every mailbox, and as few as
/// keep each command line short for a list of them (RFC 5258 patterns). A
/// server may leave out a mailbox it could not look up (RFC 5819), so a
/// missing name means "unknown", not "unchanged". `numbered` is for servers
/// with CONDSTORE.
pub async fn list_status(
    session: &mut Session,
    mailboxes: Option<&[&str]>,
    numbered: bool,
) -> Result<HashMap<String, MailboxStatus>> {
    with_deadline("LIST-STATUS", METADATA_TIMEOUT, async {
        let mut statuses = HashMap::new();
        for patterns in list_status_patterns(mailboxes) {
            list_status_inner(session, &patterns, numbered, &mut statuses).await?;
        }
        Ok(statuses)
    })
    .await
}

/// The mailbox argument of each LIST-STATUS command that reports
/// `mailboxes`: all of them when None. A name no quoted string can carry
/// goes unreported.
fn list_status_patterns(mailboxes: Option<&[&str]>) -> Vec<String> {
    let Some(mailboxes) = mailboxes else {
        return vec!["\"*\"".into()];
    };
    let mut commands = Vec::new();
    let mut patterns = String::new();
    for quoted in mailboxes.iter().filter_map(|name| quoted_mailbox(name)) {
        // The space before the name and the parentheses around the list.
        if !patterns.is_empty() && patterns.len() + quoted.len() + 3 > LIST_PATTERNS_MAX {
            commands.push(format!("({patterns})"));
            patterns.clear();
        }
        if !patterns.is_empty() {
            patterns.push(' ');
        }
        patterns.push_str(&quoted);
    }
    if !patterns.is_empty() {
        commands.push(format!("({patterns})"));
    }
    commands
}

async fn list_status_inner(
    session: &mut Session,
    patterns: &str,
    numbered: bool,
    statuses: &mut HashMap<String, MailboxStatus>,
) -> Result<()> {
    use async_imap::imap_proto::{MailboxDatum, Response, Status};
    let tag = session
        .run_command(format!(
            "LIST \"\" {patterns} RETURN (STATUS {})",
            status_items(numbered)
        ))
        .await
        .map_err(command_error)?;
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|e| CoreError::Imap(e.to_string()))?
            .ok_or_else(|| CoreError::Imap("connection closed during LIST-STATUS".into()))?;
        match response.parsed() {
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                return match status {
                    Status::Ok => Ok(()),
                    _ => Err(refusal(ServerReply::from_outcome(
                        *status == Status::Bad,
                        outcome,
                    ))),
                };
            }
            Response::MailboxData(MailboxDatum::Status { mailbox, status }) => {
                statuses.insert(mailbox.to_string(), mailbox_status(status));
            }
            // LIST replies, and changes to the selected mailbox, which its
            // next SELECT reads again.
            _ => {}
        }
    }
}

/// What a push during IDLE says changed in the selected mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxChange {
    /// New mail (EXISTS), or a push that names nothing more specific.
    Arrival,
    /// A message's flags changed, as when it is read on another device.
    Flags,
    /// A message was removed.
    Removal,
}

impl MailboxChange {
    fn of(response: &async_imap::imap_proto::Response<'_>) -> Self {
        use async_imap::imap_proto::Response;
        match response {
            Response::Fetch(..) => Self::Flags,
            Response::Expunge(_) | Response::Vanished { .. } => Self::Removal,
            _ => Self::Arrival,
        }
    }
}

/// What a server said of the selected mailbox without being asked, from its
/// SELECT on. It may do so with the answer to any command (RFC 9051 section
/// 5.2), so before a wait in IDLE has begun and with the answer to DONE too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unasked {
    /// How many messages the mailbox has by now (RFC 9051 sections 7.4.1 and
    /// 7.5.1).
    pub messages: u32,
    /// How many came.
    pub came: u32,
    pub flags: bool,
    pub removals: bool,
    /// How many messages the mailbox had when the last sync was made for
    /// what the server said before a wait. The same again is nothing new.
    pub synced_for: Option<u32>,
    /// The wait ended before it began, for what the server had said by then.
    pub before_wait: bool,
}

impl Unasked {
    /// From the SELECT on that `selected` answers. What the session kept
    /// from before it is of no use any more.
    pub fn since(session: &Session, selected: &SelectedFolder) -> Self {
        while session.unsolicited_responses.try_recv().is_ok() {}
        Self {
            messages: selected.exists,
            ..Self::default()
        }
    }

    fn note(&mut self, response: &async_imap::imap_proto::Response<'_>) {
        use async_imap::imap_proto::{MailboxDatum, Response};
        match response {
            Response::MailboxData(MailboxDatum::Exists(messages)) => self.exists(*messages),
            Response::Expunge(_) => self.expunged(),
            Response::Vanished { .. } => self.removals = true,
            Response::Fetch(..) => self.flags = true,
            _ => {}
        }
    }

    /// The number alone tells of nothing: a server may repeat it. It doesn't
    /// go down this way, only with EXPUNGE.
    fn exists(&mut self, messages: u32) {
        self.came += messages.saturating_sub(self.messages);
        self.messages = messages;
    }

    fn expunged(&mut self) {
        self.removals = true;
        self.messages = self.messages.saturating_sub(1);
    }

    /// Take what async-imap put aside while it read the answer to a command,
    /// each from `kept`.
    fn take(&mut self, kept: impl Fn() -> Option<async_imap::types::UnsolicitedResponse>) {
        use async_imap::types::UnsolicitedResponse;
        while let Some(response) = kept() {
            match response {
                UnsolicitedResponse::Exists(messages) => self.exists(messages),
                UnsolicitedResponse::Expunge(_) => self.expunged(),
                UnsolicitedResponse::Other(response) => self.note(response.parsed()),
                _ => {}
            }
        }
    }

    /// What changed, or `None`.
    pub fn change(&self) -> Option<MailboxChange> {
        if self.came > 0 {
            Some(MailboxChange::Arrival)
        } else if self.removals {
            Some(MailboxChange::Removal)
        } else {
            self.flags.then_some(MailboxChange::Flags)
        }
    }

    /// Whether `response` only repeats the number of messages. RECENT comes
    /// along with it, and new mail always shows in EXISTS (RFC 3501 section
    /// 7.3.1).
    fn repeated_by(&self, response: &async_imap::imap_proto::Response<'_>) -> bool {
        use async_imap::imap_proto::{MailboxDatum, Response};
        match response {
            Response::MailboxData(MailboxDatum::Exists(messages)) => *messages == self.messages,
            Response::MailboxData(MailboxDatum::Recent(_)) => true,
            _ => false,
        }
    }

    /// What changed that no sync was made for yet. Told by the number of
    /// messages alone: a second change right after such a sync that leaves
    /// the number as it was shows with the next check, as otherwise a server
    /// that tells the same flags before each wait would never get to one.
    pub fn news(&self) -> Option<MailboxChange> {
        self.change()
            .filter(|_| self.synced_for != Some(self.messages))
    }
}

/// Why an `idle_wait` returned. Generic over the actor's command type `C` so
/// this module stays free of any `sync::engine` dependency.
pub enum IdleOutcome<C> {
    /// The server pushed a change to the selected mailbox: run a sync.
    Activity(MailboxChange),
    /// The max-idle cap elapsed with no activity: run a sync as a backstop.
    Timeout,
    /// A command arrived on the actor channel; hand it back to the caller.
    Command(C),
    /// The command channel closed (sender dropped): caller should shut down.
    ChannelClosed,
}

/// Enter IDLE on the currently-selected mailbox and wait until the server
/// reports activity, `max` elapses, or a command arrives on `rx` - whichever
/// comes first. The lines a server sends to keep the connection alive don't
/// make `max` start again. Always leaves IDLE (`DONE`) on the happy path so
/// the returned session is reusable. On any IMAP/IO error the session is
/// consumed and `Err` is returned; the caller must reconnect. After a command
/// that `returns` names, which says that the network came back, a dead
/// connection shows it within [`ANSWER_TIMEOUT`]. With `unasked`, what the
/// server said before the wait began ends it at once, and what it says with
/// the answer to DONE is added there. Then the number of messages it had
/// already doesn't end the wait either.
pub async fn idle_wait<C>(
    session: Session,
    rx: &mut tokio::sync::mpsc::Receiver<C>,
    max: std::time::Duration,
    returns: impl Fn(&C) -> bool,
    mut unasked: Option<&mut Unasked>,
) -> Result<(Session, IdleOutcome<C>)> {
    use async_imap::extensions::idle::IdleResponse;

    let kept = session.unsolicited_responses.clone();
    let kept = || kept.try_recv().ok();
    let mut idle = session.idle();
    with_deadline("IDLE", METADATA_TIMEOUT, async {
        idle.init()
            .await
            .map_err(|e| CoreError::Imap(e.to_string()))
    })
    .await?;

    let early = unasked.as_deref_mut().and_then(|unasked| {
        unasked.take(kept);
        let news = unasked.news();
        unasked.before_wait = news.is_some();
        news
    });

    // `wait_with_timeout` starts its own time again with every line, so on a
    // server that sends "* OK Still here" more often it never ends.
    let ends = tokio::time::Instant::now() + max;
    // The wait future borrows `idle` mutably and `done()` consumes it, so the
    // future and its StopSource must live only inside this block and be dropped
    // before we call `done()`. `_stop` is named (not a bare `_`) so it is NOT
    // dropped early - dropping it would interrupt the wait immediately.
    let outcome = loop {
        if let Some(change) = early {
            break IdleOutcome::Activity(change);
        }
        let (wait_fut, _stop) = idle.wait_with_timeout(max);
        tokio::pin!(wait_fut);
        break tokio::select! {
            // A push that came by then goes first, as it says what changed.
            biased;
            res = &mut wait_fut => match res {
                Ok(IdleResponse::NewData(data)) => {
                    let known = unasked.as_deref();
                    if known.is_some_and(|known| known.repeated_by(data.parsed())) {
                        continue;
                    }
                    if let Some(unasked) = unasked.as_deref_mut() {
                        unasked.note(data.parsed());
                    }
                    IdleOutcome::Activity(MailboxChange::of(data.parsed()))
                }
                // We interrupt via `rx.recv()`, not the StopSource, so a
                // ManualInterrupt here is unexpected; treat it as a backstop.
                Ok(IdleResponse::Timeout) | Ok(IdleResponse::ManualInterrupt) => IdleOutcome::Timeout,
                // Connection broke mid-IDLE: don't attempt DONE on a dead
                // socket. Dropping `idle` closes it; the caller reconnects.
                Err(e) => return Err(CoreError::Imap(e.to_string())),
            },
            cmd = rx.recv() => match cmd {
                Some(c) => IdleOutcome::Command(c),
                None => IdleOutcome::ChannelClosed,
            },
            () = tokio::time::sleep_until(ends) => IdleOutcome::Timeout,
        };
    };

    // Leave IDLE. Bound DONE so a server that never acks can't wedge the actor.
    let done = net::timeouts::scaled(match &outcome {
        IdleOutcome::Command(command) if returns(command) => ANSWER_TIMEOUT,
        _ => std::time::Duration::from_secs(10),
    });
    let session = match tokio::time::timeout(done, idle.done()).await {
        Ok(r) => r.map_err(|e| CoreError::Imap(e.to_string()))?,
        Err(_) => return Err(CoreError::Imap("IDLE DONE timed out".into())),
    };
    if let Some(unasked) = unasked {
        unasked.take(kept);
    }
    Ok((session, outcome))
}

/// Compress a sorted UID list into an IMAP set string ("1:5,8,10:12").
pub fn uid_set(uids: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < uids.len() {
        let start = uids[i];
        let mut end = start;
        while i + 1 < uids.len() && end.checked_add(1) == Some(uids[i + 1]) {
            i += 1;
            end = uids[i];
        }
        if start == end {
            parts.push(start.to_string());
        } else {
            parts.push(format!("{start}:{end}"));
        }
        i += 1;
    }
    parts.join(",")
}

#[cfg(test)]
mod idle_tests {
    use super::{IdleOutcome, ImapStream, Session, idle_wait};
    use crate::net::MailStream;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    /// A server that says it is still there every 20 ms of IDLE, and passes
    /// on what it is asked.
    async fn talkative() -> (Session, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tell, asked) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let (read, mut write) = tcp.into_split();
            let mut lines = BufReader::new(read).lines();
            let mut idle = None;
            loop {
                let line = tokio::select! {
                    line = lines.next_line() => line,
                    () = tokio::time::sleep(Duration::from_millis(20)), if idle.is_some() => {
                        if write.write_all(b"* OK Still here\r\n").await.is_err() {
                            return;
                        }
                        continue;
                    }
                };
                let Ok(Some(line)) = line else { return };
                let (tag, verb) = line.split_once(' ').unwrap_or(("", &line));
                let reply = match verb {
                    "IDLE" => {
                        idle = Some(tag.to_owned());
                        "+ idling\r\n".to_owned()
                    }
                    "DONE" => format!("{} OK done\r\n", idle.take().unwrap()),
                    _ => format!("{tag} OK done\r\n"),
                };
                let _ = tell.send(verb.split(' ').next().unwrap().to_owned());
                if write.write_all(reply.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        let tcp = TcpStream::connect(address).await.unwrap();
        let stream = ImapStream::new(MailStream::Plain(tcp));
        let login = async_imap::Client::new(stream).login("user", "pass").await;
        let Ok(session) = login else {
            panic!("no login");
        };
        (session, asked)
    }

    #[tokio::test]
    async fn lines_that_keep_the_connection_alive_dont_put_off_the_end_of_the_wait() {
        let (session, mut asked) = talkative().await;
        let (_commands, mut rx) = mpsc::channel::<()>(1);
        let wait = idle_wait(
            session,
            &mut rx,
            Duration::from_millis(300),
            |()| false,
            None,
        );
        let (mut session, outcome) = tokio::time::timeout(Duration::from_secs(20), wait)
            .await
            .expect("the wait never ended")
            .unwrap();
        assert!(matches!(outcome, IdleOutcome::Timeout));
        session.noop().await.unwrap();
        for verb in ["LOGIN", "IDLE", "DONE", "NOOP"] {
            assert_eq!(asked.recv().await.as_deref(), Some(verb));
        }
    }
}

#[cfg(test)]
mod greeting_tests {
    use super::{ImapCredentials, connect_as};
    use crate::models::{ConnectionSecurity, MailConnectionSettings};
    use crate::net::proxy::Owner;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// The error of signing in to a server that says only `greeting`, and
    /// what it was sent.
    async fn sign_in(security: ConnectionSecurity, greeting: &'static str) -> (String, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            tcp.write_all(greeting.as_bytes()).await.unwrap();
            tcp.shutdown().await.unwrap();
            let mut sent = String::new();
            tcp.read_to_string(&mut sent).await.unwrap();
            sent
        });
        let credentials = ImapCredentials::Password {
            user: "ana@example.com".into(),
            password: "secret".into(),
        };
        let settings = MailConnectionSettings::new(security, security);
        let Err(error) = connect_as(Owner::App, "127.0.0.1", port, credentials, &settings).await
        else {
            panic!("signed in after {greeting:?}");
        };
        (error.to_string(), server.await.unwrap())
    }

    /// A port that another protocol answers on is told in words, not as the
    /// bytes that couldn't be parsed (#1812), and is sent nothing.
    #[tokio::test]
    async fn another_protocols_greeting_asks_to_check_the_port() {
        for greeting in [
            "220 mail.example.com ESMTP\r\n",
            "220-mail.example.com ESMTP\r\n220 Welcome\r\n",
            "220 OK\r\n",
            "+OK POP3 ready\r\n",
            "\"IMPLEMENTATION\" \"Example\"\r\nOK\r\n",
            "SSH-2.0-Example\r\n",
        ] {
            for security in [ConnectionSecurity::None, ConnectionSecurity::Starttls] {
                let (error, sent) = sign_in(security, greeting).await;
                assert!(
                    error.contains("didn't answer as an IMAP server does"),
                    "{security:?} {greeting:?}: {error}"
                );
                assert!(error.contains("check the server port"), "{error}");
                assert!(!error.contains("input: ["), "{error}");
                assert!(!error.contains(greeting.trim_end()), "{error}");
                assert_eq!(sent, "", "{security:?} {greeting:?}");
            }
        }
    }

    /// An IMAP server that turns the connection away is still an IMAP server.
    #[tokio::test]
    async fn an_imap_server_that_says_bye_isnt_blamed_on_the_port() {
        for security in [ConnectionSecurity::None, ConnectionSecurity::Starttls] {
            let (error, _) = sign_in(security, "* BYE Too busy\r\n").await;
            assert!(
                !error.contains("didn't answer as an IMAP server does"),
                "{security:?}: {error}"
            );
        }
    }
}

#[cfg(test)]
mod start_tls_tests {
    use super::start_tls;
    use crate::error::CoreError;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    /// A server that greets, then answers STARTTLS with `answer` in a
    /// single write.
    async fn upgrade(answer: &'static [u8]) -> crate::error::Result<TcpStream> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(tcp);
            stream.write_all(b"* OK IMAP4rev1 ready\r\n").await.unwrap();
            let mut command = String::new();
            stream.read_line(&mut command).await.unwrap();
            assert_eq!(command, "a1 STARTTLS\r\n");
            stream.write_all(answer).await.unwrap();
            // Hold the connection open while the client looks.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        start_tls(TcpStream::connect(address).await.unwrap()).await
    }

    #[tokio::test]
    async fn bytes_before_the_handshake_end_the_connection() {
        let error = upgrade(b"a1 OK Begin TLS\r\n* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\n")
            .await
            .unwrap_err();
        assert!(matches!(error, CoreError::Tls(_)), "{error}");
        assert!(
            error.to_string().contains("before the TLS handshake"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_agreement_alone_leaves_the_connection_to_tls() {
        assert!(
            upgrade(b"* CAPABILITY IMAP4rev1\r\na1 OK Begin TLS\r\n")
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_refusal_or_a_literal_ends_the_connection() {
        let refused = upgrade(b"a1 NO not now\r\n").await.unwrap_err();
        assert!(
            refused.to_string().contains("STARTTLS was rejected"),
            "{refused}"
        );
        assert!(
            upgrade(b"* 1 FETCH (BODY[] {5}\r\nhello)\r\na1 OK\r\n")
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MIME_PLAN_QUERY, PLAIN_UNUSABLE, PartLocation, PartRequest, ServerReply,
        SignInCapabilities, SignInFailure, SignInTarget, command_error, normalized_uid_set,
        section_fetch_query, server_key, suggested_backoff,
    };
    use crate::error::{CoreError, LimitKind};
    use base64::Engine as _;
    use std::time::Duration;

    /// The headers fetched carry Reply-To, which a reply answers (#767),
    /// also with the headers rules ask for after it.
    #[test]
    fn header_fetches_ask_for_reply_to() {
        for section in [
            super::header_section(&[]),
            super::header_section(&["X-Spam".to_owned()]),
        ] {
            assert!(section.contains(" FROM REPLY-TO TO "), "{section}");
        }
    }

    #[test]
    fn idle_pushes_name_what_changed() {
        use super::MailboxChange;
        use async_imap::imap_proto::{MailboxDatum, Response};
        assert_eq!(
            MailboxChange::of(&Response::Fetch(3, Vec::new())),
            MailboxChange::Flags
        );
        assert_eq!(
            MailboxChange::of(&Response::Expunge(3)),
            MailboxChange::Removal
        );
        assert_eq!(
            MailboxChange::of(&Response::MailboxData(MailboxDatum::Exists(4))),
            MailboxChange::Arrival
        );
    }

    const TARGET: SignInTarget<'static> = SignInTarget {
        host: "mail.example.com",
        port: 993,
        encrypted: true,
    };

    fn reply(bad: bool, code: Option<&str>, text: &str) -> ServerReply {
        ServerReply {
            bad,
            code: code.map(str::to_owned),
            text: text.to_owned(),
        }
    }

    /// What async-imap's own LOGIN returns for a server's reply, so the tests
    /// read async-imap's real formatting.
    async fn refused_login(reply: &'static str) -> async_imap::error::Error {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut read = BufReader::new(read);
            let mut command = String::new();
            read.read_line(&mut command).await.unwrap();
            let tag = command.split_whitespace().next().unwrap().to_owned();
            write
                .write_all(format!("{tag} {reply}\r\n").as_bytes())
                .await
                .unwrap();
            // Stay connected until the client is done with the reply.
            read.read_line(&mut command).await.unwrap();
        });
        let Err((error, client)) = async_imap::Client::new(client)
            .login("user", "password")
            .await
        else {
            panic!("the server accepted the sign-in");
        };
        drop(client);
        server.await.unwrap();
        error
    }

    #[tokio::test]
    async fn sign_in_refusals_are_sorted_by_response_code() {
        for (server, expected) in [
            (
                "NO [AUTHENTICATIONFAILED] Authentication failed.",
                SignInFailure::Rejected(reply(
                    false,
                    Some("AUTHENTICATIONFAILED"),
                    "[AUTHENTICATIONFAILED] Authentication failed.",
                )),
            ),
            (
                "NO LOGIN failed.",
                SignInFailure::Rejected(reply(false, None, "LOGIN failed.")),
            ),
            (
                "NO [EXPIRED] That password isn't valid any more",
                SignInFailure::Rejected(reply(
                    false,
                    Some("EXPIRED"),
                    "[EXPIRED] That password isn't valid any more",
                )),
            ),
            (
                "NO [ALERT] Please log in via your web browser",
                SignInFailure::Rejected(reply(
                    false,
                    Some("ALERT"),
                    "Please log in via your web browser",
                )),
            ),
            (
                "BAD Error in IMAP command LOGIN: Invalid characters",
                SignInFailure::Rejected(reply(
                    true,
                    None,
                    "Error in IMAP command LOGIN: Invalid characters",
                )),
            ),
            (
                "NO [UNAVAILABLE] Temporary authentication failure.",
                SignInFailure::Unavailable(reply(
                    false,
                    Some("UNAVAILABLE"),
                    "[UNAVAILABLE] Temporary authentication failure.",
                )),
            ),
            (
                "NO [CONTACTADMIN] Account suspended",
                SignInFailure::Refused(reply(
                    false,
                    Some("CONTACTADMIN"),
                    "[CONTACTADMIN] Account suspended",
                )),
            ),
            // Gmail's limits come as an ALERT, which isn't about the password.
            (
                "NO [ALERT] Account exceeded command or bandwidth limits. (Failure)",
                SignInFailure::Limited(
                    reply(
                        false,
                        Some("ALERT"),
                        "Account exceeded command or bandwidth limits. (Failure)",
                    ),
                    LimitKind::Requests,
                ),
            ),
            (
                "NO [ALERT] Too many simultaneous connections. (Failure)",
                SignInFailure::Limited(
                    reply(
                        false,
                        Some("ALERT"),
                        "Too many simultaneous connections. (Failure)",
                    ),
                    LimitKind::Connections,
                ),
            ),
            // Dovecot 2.3 and 2.4 over mail_max_userip_connections.
            (
                "NO [UNAVAILABLE] Maximum number of connections from user+IP exceeded (mail_max_userip_connections=10)",
                SignInFailure::Limited(
                    reply(
                        false,
                        Some("UNAVAILABLE"),
                        "[UNAVAILABLE] Maximum number of connections from user+IP exceeded (mail_max_userip_connections=10)",
                    ),
                    LimitKind::Connections,
                ),
            ),
            (
                "NO [LIMIT] Maximum number of connections from user+IP exceeded (mail_max_userip_connections=10)",
                SignInFailure::Limited(
                    reply(
                        false,
                        Some("LIMIT"),
                        "[LIMIT] Maximum number of connections from user+IP exceeded (mail_max_userip_connections=10)",
                    ),
                    LimitKind::Connections,
                ),
            ),
            (
                "NO [LIMIT] Rate limit hit.",
                SignInFailure::Limited(
                    reply(false, Some("LIMIT"), "[LIMIT] Rate limit hit."),
                    LimitKind::Requests,
                ),
            ),
            (
                "NO [LIMIT] Try again in a while",
                SignInFailure::Limited(
                    reply(false, Some("LIMIT"), "[LIMIT] Try again in a while"),
                    LimitKind::Requests,
                ),
            ),
            (
                "NO [INUSE] Mailbox is locked by another session",
                SignInFailure::Limited(
                    reply(
                        false,
                        Some("INUSE"),
                        "[INUSE] Mailbox is locked by another session",
                    ),
                    LimitKind::Busy,
                ),
            ),
            // UTF-8, quotes and backslashes come back exactly as sent.
            (
                "NO [AUTHENTICATIONFAILED] Échec de l'authentification – \"réessayez\" \\o/",
                SignInFailure::Rejected(reply(
                    false,
                    Some("AUTHENTICATIONFAILED"),
                    "[AUTHENTICATIONFAILED] Échec de l'authentification – \"réessayez\" \\o/",
                )),
            ),
        ] {
            assert_eq!(
                SignInFailure::from_imap(refused_login(server).await),
                expected,
                "{server}"
            );
        }
    }

    #[tokio::test]
    async fn a_dropped_connection_is_not_a_refusal() {
        let (client, server) = tokio::io::duplex(64);
        drop(server);
        let Err((error, _)) = async_imap::Client::new(client)
            .login("user", "password")
            .await
        else {
            panic!("signed in without a server");
        };
        assert!(matches!(
            SignInFailure::from_imap(error),
            SignInFailure::Transport(_)
        ));
    }

    /// What async-imap's own SELECT returns for a server's reply. It writes
    /// a refused SELECT, EXAMINE or STATUS unlike a refused LOGIN.
    async fn refused_select(reply: &'static str) -> async_imap::error::Error {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut read = BufReader::new(read);
            let mut command = String::new();
            for answer in ["OK signed in", reply] {
                command.clear();
                read.read_line(&mut command).await.unwrap();
                let tag = command.split_whitespace().next().unwrap().to_owned();
                write
                    .write_all(format!("{tag} {answer}\r\n").as_bytes())
                    .await
                    .unwrap();
            }
            // Stay connected until the client is done with the reply.
            read.read_line(&mut command).await.unwrap();
        });
        let Ok(mut session) = async_imap::Client::new(client)
            .login("user", "password")
            .await
        else {
            panic!("the server refused the sign-in");
        };
        let Err(error) = session.select("Gone").await else {
            panic!("the server opened the folder");
        };
        drop(session);
        server.await.unwrap();
        error
    }

    #[tokio::test]
    async fn a_refusal_keeps_the_server_reply_and_is_not_a_broken_connection() {
        for server in [
            // Gmail, once a label is renamed or deleted (issue #215).
            "NO [NONEXISTENT] Unknown Mailbox: Gone (now in authenticated state) (Failure)",
            // imap-proto takes the codes it knows out of the text.
            "NO [TRYCREATE] Mailbox doesn't exist: Gone",
            "NO Mailbox does not exist",
            "BAD Error in IMAP command SELECT: Invalid mailbox name",
            "NO [NONEXISTENT] Ordner \"Gelöscht\" fehlt \\o/",
        ] {
            match command_error(refused_select(server).await) {
                CoreError::ImapRefused(reply) => assert_eq!(reply, server),
                other => panic!("{server}: {other:?}"),
            }
        }
        match command_error(refused_login("NO [UNAVAILABLE] Try again later").await) {
            CoreError::ImapRefused(reply) => assert_eq!(reply, "NO [UNAVAILABLE] Try again later"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            command_error(async_imap::error::Error::ConnectionLost),
            CoreError::Imap(_)
        ));
    }

    #[tokio::test]
    async fn a_command_refused_for_a_limit_asks_to_wait() {
        // Exchange Online names the wait.
        let throttled = "BAD Request is throttled. Suggested Backoff Time: 165839 milliseconds";
        match command_error(refused_select(throttled).await) {
            CoreError::RateLimited {
                kind,
                retry_after,
                detail,
                ..
            } => {
                assert_eq!(kind, LimitKind::Requests);
                assert_eq!(retry_after, Some(Duration::from_millis(165_839)));
                assert_eq!(detail, throttled);
            }
            other => panic!("{other:?}"),
        }
        // Yahoo turns down a command once it rate-limits the account.
        assert!(matches!(
            command_error(refused_select("NO [LIMIT] Rate limit hit.").await),
            CoreError::RateLimited {
                kind: LimitKind::Requests,
                retry_after: None,
                ..
            }
        ));
        // A code alone is about the command: LIMIT is about too many flags
        // in RFC 5530's own example.
        let flags = "NO [LIMIT] At most 32 flags in one mailbox";
        match command_error(refused_select(flags).await) {
            CoreError::ImapRefused(reply) => assert_eq!(reply, flags),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn exchange_names_its_backoff_in_milliseconds_or_seconds() {
        assert_eq!(
            suggested_backoff("Request is throttled. Suggested Backoff Time: 2500 milliseconds"),
            Some(Duration::from_millis(2500))
        );
        assert_eq!(
            suggested_backoff("suggested backoff time: 30 s"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(suggested_backoff("Request is throttled."), None);
        assert_eq!(suggested_backoff("Suggested Backoff Time: soon"), None);
    }

    #[test]
    fn a_limit_at_sign_in_is_not_a_wrong_password() {
        let error = SignInFailure::Limited(
            reply(
                false,
                Some("ALERT"),
                "Account exceeded command or bandwidth limits. (Failure)",
            ),
            LimitKind::Requests,
        )
        .into_error(TARGET, "jane@example.com");
        match error {
            CoreError::RateLimited {
                service,
                kind,
                retry_after,
                ..
            } => {
                assert_eq!(service, "mail.example.com");
                assert_eq!(kind, LimitKind::Requests);
                assert_eq!(retry_after, None);
            }
            other => panic!("{other:?}"),
        }
        // A limit never goes on to try LOGIN after AUTHENTICATE PLAIN.
        let limited = SignInFailure::Limited(
            reply(false, Some("LIMIT"), "[LIMIT] Rate limit hit."),
            LimitKind::Requests,
        );
        assert!(!limited.allows_login_after_plain(true));
        assert!(!limited.allows_login_after_plain(false));
    }

    #[test]
    fn sign_in_errors_name_the_server_and_username() {
        let rejected = reply(
            false,
            Some("AUTHENTICATIONFAILED"),
            "[AUTHENTICATIONFAILED] Authentication failed.",
        );
        let error =
            SignInFailure::Rejected(rejected.clone()).into_error(TARGET, "jane@example.com");
        assert!(matches!(error, CoreError::Auth(_)));
        assert_eq!(
            error.to_string(),
            "auth failed: mail.example.com rejected the username jane@example.com or its password ([AUTHENTICATIONFAILED] Authentication failed.)"
        );

        // Only rejections wait for the user. The rest is retried like any
        // other connection problem.
        for failure in [
            SignInFailure::Unavailable(reply(
                false,
                Some("UNAVAILABLE"),
                "[UNAVAILABLE] Try later",
            )),
            SignInFailure::Refused(reply(false, Some("CONTACTADMIN"), "[CONTACTADMIN] Call us")),
            SignInFailure::Transport("connection lost".into()),
        ] {
            let error = failure.into_error(TARGET, "jane");
            assert!(matches!(error, CoreError::Imap(_)), "{error}");
            assert!(error.to_string().contains("mail.example.com"), "{error}");
        }

        let plain = SignInTarget {
            encrypted: false,
            ..TARGET
        };
        let error = SignInFailure::Rejected(rejected).into_error(plain, "jane");
        assert!(
            error.to_string().contains(
                "(unverified reply over an unencrypted connection: [AUTHENTICATIONFAILED] Authentication failed.)"
            ),
            "{error}"
        );
    }

    /// The server side of a scripted IMAP conversation.
    pub(super) struct ScriptedServer {
        read: tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    }

    impl ScriptedServer {
        fn start() -> (tokio::io::DuplexStream, Self) {
            let (client, server) = tokio::io::duplex(4096);
            let (read, write) = tokio::io::split(server);
            let read = tokio::io::BufReader::new(read);
            (client, Self { read, write })
        }

        /// The client's next line, or None once it hung up.
        async fn next_line(&mut self) -> Option<String> {
            use tokio::io::AsyncBufReadExt;
            let mut line = String::new();
            (self.read.read_line(&mut line).await.unwrap() > 0).then_some(line)
        }

        /// Expect a command, returning its tag.
        pub(super) async fn expect(&mut self, command: &str) -> String {
            let line = self.next_line().await.expect("the client hung up");
            let (tag, rest) = line.split_once(' ').unwrap();
            assert!(
                rest.starts_with(command),
                "expected {command}, got {line:?}"
            );
            tag.to_owned()
        }

        pub(super) async fn send(&mut self, line: &str) {
            use tokio::io::AsyncWriteExt;
            self.write
                .write_all(format!("{line}\r\n").as_bytes())
                .await
                .unwrap();
        }

        /// Answer AUTHENTICATE PLAIN's continuation and return the decoded
        /// credentials.
        async fn read_plain_credentials(&mut self) -> String {
            self.send("+ ").await;
            let line = self.next_line().await.unwrap();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(line.trim_end())
                .unwrap();
            String::from_utf8(decoded).unwrap()
        }
    }

    const PLAIN: SignInCapabilities = SignInCapabilities {
        plain: true,
        login_disabled: false,
    };

    fn target(host: &'static str) -> SignInTarget<'static> {
        SignInTarget { host, ..TARGET }
    }

    async fn sign_in(
        client: tokio::io::DuplexStream,
        target: SignInTarget<'static>,
        capabilities: SignInCapabilities,
    ) -> crate::error::Result<async_imap::Session<tokio::io::DuplexStream>> {
        sign_in_with(
            client,
            target,
            capabilities,
            crate::models::LoginMethod::Automatic,
        )
        .await
    }

    async fn sign_in_with(
        client: tokio::io::DuplexStream,
        target: SignInTarget<'static>,
        capabilities: SignInCapabilities,
        method: crate::models::LoginMethod,
    ) -> crate::error::Result<async_imap::Session<tokio::io::DuplexStream>> {
        super::sign_in_with_password(
            async_imap::Client::new(client),
            target,
            "jane@example.com",
            "pässwörd",
            capabilities,
            method,
        )
        .await
    }

    #[tokio::test]
    async fn an_account_set_to_login_never_tries_plain() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("LOGIN \"jane@example.com\"").await;
            server.send(&format!("{tag} OK signed in")).await;
        });
        sign_in_with(
            client,
            target("login-only.example"),
            PLAIN,
            crate::models::LoginMethod::Login,
        )
        .await
        .unwrap();
        script.await.unwrap();
    }

    #[tokio::test]
    async fn an_account_set_to_plain_tries_it_unannounced_and_never_falls_back() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server
                .send(&format!("{tag} NO AUTHENTICATE mechanism not supported"))
                .await;
        });
        let error = sign_in_with(
            client,
            target("plain-only.example"),
            SignInCapabilities::default(),
            crate::models::LoginMethod::Plain,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
        script.await.unwrap();
    }

    /// Unencrypted, a password goes out only as the server offers, whatever
    /// the account is set to.
    #[tokio::test]
    async fn a_chosen_method_sends_no_password_unannounced_without_encryption() {
        let unencrypted = SignInTarget {
            encrypted: false,
            ..target("cleartext.example")
        };
        for (method, capabilities, expected) in [
            (
                crate::models::LoginMethod::Plain,
                SignInCapabilities::default(),
                "doesn't offer PLAIN sign-in without encryption",
            ),
            (
                crate::models::LoginMethod::Plain,
                SignInCapabilities {
                    plain: false,
                    login_disabled: true,
                },
                "accepts passwords only over an encrypted connection",
            ),
            (
                crate::models::LoginMethod::Login,
                SignInCapabilities {
                    plain: true,
                    login_disabled: true,
                },
                "doesn't offer LOGIN sign-in without encryption",
            ),
        ] {
            let (client, mut server) = ScriptedServer::start();
            let script = tokio::spawn(async move {
                assert_eq!(server.next_line().await, None, "a password was sent");
            });
            let error = sign_in_with(client, unencrypted, capabilities, method)
                .await
                .err()
                .unwrap();
            assert!(error.to_string().contains(expected), "{method:?}: {error}");
            script.await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_account_set_to_login_says_when_the_server_refuses_it() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            assert_eq!(server.next_line().await, None, "a password was sent");
        });
        let error = sign_in_with(
            client,
            target("plain-only.example"),
            SignInCapabilities {
                plain: true,
                login_disabled: true,
            },
            crate::models::LoginMethod::Login,
        )
        .await
        .err()
        .unwrap();
        assert!(
            error
                .to_string()
                .contains("doesn't offer LOGIN sign-in. Choose another sign-in method."),
            "{error}"
        );
        script.await.unwrap();
    }

    #[tokio::test]
    async fn signs_in_with_plain_when_offered() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            // UTF-8 as typed, which LOGIN's quoted strings can't carry.
            assert_eq!(
                server.read_plain_credentials().await,
                "\0jane@example.com\0pässwörd"
            );
            server.send(&format!("{tag} OK signed in")).await;
        });
        sign_in(client, target("plain.example"), PLAIN)
            .await
            .unwrap();
        script.await.unwrap();
    }

    #[tokio::test]
    async fn signs_in_with_login_when_plain_is_not_offered() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("LOGIN \"jane@example.com\"").await;
            server.send(&format!("{tag} OK signed in")).await;
        });
        sign_in(
            client,
            target("login.example"),
            SignInCapabilities::default(),
        )
        .await
        .unwrap();
        script.await.unwrap();
    }

    /// fh-koeln.de and scarlet.be announce AUTH=PLAIN and refuse it before
    /// asking for credentials (K-9 Mail #9406, #2648).
    #[tokio::test]
    async fn falls_back_to_login_when_plain_is_refused_and_remembers_it() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server
                .send(&format!(
                    "{tag} NO AUTHENTICATE mechanism not supported, mate"
                ))
                .await;
            let tag = server.expect("LOGIN").await;
            server.send(&format!("{tag} OK signed in")).await;
        });
        sign_in(client, target("broken-plain.example"), PLAIN)
            .await
            .unwrap();
        script.await.unwrap();

        // The next connection goes straight to LOGIN.
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("LOGIN").await;
            server.send(&format!("{tag} OK signed in")).await;
        });
        sign_in(client, target("broken-plain.example"), PLAIN)
            .await
            .unwrap();
        script.await.unwrap();
    }

    #[tokio::test]
    async fn a_rejected_password_is_not_sent_again_with_login() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server.read_plain_credentials().await;
            server
                .send(&format!(
                    "{tag} NO [AUTHENTICATIONFAILED] Authentication failed."
                ))
                .await;
            assert_eq!(server.next_line().await, None, "credentials sent again");
        });
        let error = sign_in(client, target("rejected.example"), PLAIN)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, CoreError::Auth(_)), "{error}");
        script.await.unwrap();
    }

    #[tokio::test]
    async fn an_unexplained_plain_failure_is_tried_with_login() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server.read_plain_credentials().await;
            server.send(&format!("{tag} NO AUTHENTICATE failed.")).await;
            let tag = server.expect("LOGIN").await;
            server.send(&format!("{tag} NO LOGIN failed.")).await;
        });
        let error = sign_in(client, target("unexplained.example"), PLAIN)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, CoreError::Auth(_)), "{error}");
        script.await.unwrap();
        // Both failed, so PLAIN isn't marked as unusable.
        assert!(
            !PLAIN_UNUSABLE
                .lock()
                .unwrap()
                .contains(&server_key(target("unexplained.example")))
        );
    }

    #[tokio::test]
    async fn an_unavailable_server_is_not_tried_with_login() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server.read_plain_credentials().await;
            server
                .send(&format!(
                    "{tag} NO [UNAVAILABLE] Temporary authentication failure."
                ))
                .await;
            assert_eq!(server.next_line().await, None, "credentials sent again");
        });
        let error = sign_in(client, target("unavailable.example"), PLAIN)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, CoreError::Imap(_)), "{error}");
        script.await.unwrap();
    }

    /// A server may hang up instead of answering LOGIN after a failed
    /// AUTHENTICATE (K-9 Mail #6762). PLAIN's answer is the one to report.
    #[tokio::test]
    async fn a_hang_up_after_plain_reports_what_plain_got() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("AUTHENTICATE PLAIN").await;
            server.read_plain_credentials().await;
            server
                .send(&format!("{tag} NO Authentication failed"))
                .await;
            server.expect("LOGIN").await;
        });
        let error = sign_in(client, target("hang-up.example"), PLAIN)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, CoreError::Auth(_)), "{error}");
        assert!(
            error.to_string().contains("Authentication failed"),
            "{error}"
        );
        script.await.unwrap();
    }

    #[tokio::test]
    async fn no_password_is_sent_where_login_is_disabled() {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            assert_eq!(server.next_line().await, None, "a password was sent");
        });
        let error = sign_in(
            client,
            target("disabled.example"),
            SignInCapabilities {
                plain: false,
                login_disabled: true,
            },
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(error, CoreError::Imap(_)), "{error}");
        script.await.unwrap();
    }

    #[test]
    fn exchange_authenticated_but_not_connected_is_retryable() {
        let error = super::xoauth2_error(
            TARGET,
            "user@example.com",
            async_imap::error::Error::No(
                "code: None, info: Some(\"User is authenticated but not connected.\")".into(),
            ),
        );
        assert!(matches!(error, CoreError::Imap(_)));
    }

    #[test]
    fn ordinary_xoauth2_rejection_still_requires_reauth() {
        let no =
            |info: &str| async_imap::error::Error::No(format!("code: None, info: Some({info:?})"));
        let error = super::xoauth2_error(
            TARGET,
            "user@example.com",
            no("[AUTHENTICATIONFAILED] Invalid credentials (Failure)"),
        );
        assert!(matches!(error, CoreError::Auth(_)));
        // A server that can't check the token right now hasn't revoked it.
        let error = super::xoauth2_error(
            TARGET,
            "user@example.com",
            no("[UNAVAILABLE] Temporary System Problem. Try again later"),
        );
        assert!(matches!(error, CoreError::Imap(_)));
    }

    /// Google's words get through with either way it can mark them.
    #[tokio::test]
    async fn googles_request_for_an_app_password_is_kept() {
        for reply in [
            "NO [ALERT] Application-specific password required: https://support.google.com/accounts/answer/185833 (Failure)",
            "NO Application-specific password required: https://support.google.com/accounts/answer/185833 (Failure)",
        ] {
            let error = super::SignInFailure::from_imap(refused_login(reply).await)
                .into_error(TARGET, "jane@gmail.com");
            assert!(
                matches!(&error, CoreError::Auth(answer)
                    if answer.contains("Application-specific password required: https://support.google.com/accounts/answer/185833")),
                "{error:?}"
            );
        }
    }

    #[test]
    fn uid_set_compresses() {
        assert_eq!(super::uid_set(&[1, 2, 3, 5, 7, 8]), "1:3,5,7:8");
        assert_eq!(super::uid_set(&[]), "");
        assert_eq!(super::uid_set(&[42]), "42");
        assert_eq!(super::uid_set(&[u32::MAX]), u32::MAX.to_string());
    }

    #[test]
    fn modified_utf7_round_trips_unicode_and_ampersands() {
        for name in ["Inbox", "A & B", "📁 Projects", "🚗🚙", "旅行/東京", "😀"] {
            assert_eq!(
                super::decode_mailbox_name(&super::encode_mailbox_name(name)),
                name
            );
        }
        assert_eq!(super::decode_mailbox_name("Envoy&AOk-"), "Envoyé");
        assert_eq!(super::decode_mailbox_name("&Jjo-"), "☺");
    }

    #[test]
    fn malformed_modified_utf7_is_preserved() {
        for name in ["broken&", "broken&ab-", "broken&!!!!-"] {
            assert_eq!(super::decode_mailbox_name(name), name);
        }
    }

    #[test]
    fn batch_uid_set_is_sorted_deduplicated_and_rejects_zero() {
        assert_eq!(normalized_uid_set(&[9, 2, 3, 2, 4]).unwrap(), "2:4,9");
        assert_eq!(normalized_uid_set(&[]).unwrap(), "");
        assert!(normalized_uid_set(&[1, 0, 2]).is_err());
    }

    fn part(section: &str, whole_body: bool) -> PartLocation {
        PartLocation {
            section: section.into(),
            whole_body,
        }
    }

    fn requests(parts: &[PartLocation]) -> crate::error::Result<Vec<PartRequest>> {
        parts.iter().map(PartRequest::new).collect()
    }

    #[test]
    fn selective_section_query_accepts_only_numeric_paths() {
        let parts = requests(&[part("1", false), part("2.3", false)]).unwrap();
        assert_eq!(
            section_fetch_query(&parts),
            "(UID BODY.PEEK[1.MIME] BODY.PEEK[1] BODY.PEEK[2.3.MIME] BODY.PEEK[2.3])"
        );

        for invalid in [
            "",
            "0",
            "1.0",
            "1..2",
            "1] BODY.PEEK[]",
            "-1",
            "+1",
            "01",
            "1.a",
        ] {
            for whole_body in [false, true] {
                assert!(
                    PartRequest::new(&part(invalid, whole_body)).is_err(),
                    "accepted invalid section {invalid:?}"
                );
            }
        }
    }

    /// RFC 3501 section 6.4.5 gives a message that isn't multipart only a
    /// part 1, and servers differ on what `1.MIME` holds for it.
    #[test]
    fn a_whole_body_is_read_through_its_message() {
        use async_imap::imap_proto::{MessageSection, SectionPath};

        let parts = requests(&[part("1", true)]).unwrap();
        assert_eq!(
            section_fetch_query(&parts),
            "(UID BODY.PEEK[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT])"
        );
        assert_eq!(parts[0].header, SectionPath::Full(MessageSection::Header));
        assert_eq!(parts[0].body, SectionPath::Full(MessageSection::Text));

        // The body of the message part at 2.3, beside a part of a multipart.
        let parts = requests(&[part("1", false), part("2.3.1", true)]).unwrap();
        assert_eq!(
            section_fetch_query(&parts),
            "(UID BODY.PEEK[1.MIME] BODY.PEEK[1] BODY.PEEK[2.3.HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[2.3.TEXT])"
        );
        assert_eq!(
            parts[1].header,
            SectionPath::Part(vec![2, 3], Some(MessageSection::Header))
        );
        assert_eq!(
            parts[1].body,
            SectionPath::Part(vec![2, 3], Some(MessageSection::Text))
        );
        assert_eq!(parts[1].section, "2.3.1");

        // A whole body is always part 1 of its message.
        for invalid in ["2", "2.3", "1.2"] {
            assert!(PartRequest::new(&part(invalid, true)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn mime_plan_batch_query_is_bodystructure_only() {
        assert_eq!(MIME_PLAN_QUERY, "(UID BODYSTRUCTURE)");
        for excluded in ["FLAGS", "INTERNALDATE", "RFC822.SIZE", "HEADER.FIELDS"] {
            assert!(!MIME_PLAN_QUERY.contains(excluded));
        }
    }

    #[test]
    fn list_status_asks_for_every_mailbox_or_the_named_ones() {
        use super::{LIST_PATTERNS_MAX, list_status_patterns, quoted_mailbox};
        assert_eq!(list_status_patterns(None), ["\"*\""]);
        assert!(list_status_patterns(Some(&[])).is_empty());
        assert_eq!(
            list_status_patterns(Some(&["INBOX", r#"Say "hi"\now"#, "Bad\r\nname"])),
            [r#"("INBOX" "Say \"hi\"\\now")"#]
        );
        assert_eq!(quoted_mailbox("a\0b"), None);

        // A long list is split so no command line runs past the limit, and
        // every name is asked for once.
        let names = (0..2000)
            .map(|i| format!("Shared/Folder {i}"))
            .collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let commands = list_status_patterns(Some(&names));
        assert!(commands.len() > 1);
        assert!(
            commands
                .iter()
                .all(|command| command.len() <= LIST_PATTERNS_MAX)
        );
        let asked = commands
            .iter()
            .flat_map(|command| command.trim_matches(['(', ')']).split("\" \""))
            .count();
        assert_eq!(asked, names.len());
    }

    #[test]
    fn a_literal_waits_unless_the_server_takes_it_without() {
        use super::{Literals, literal_pieces};
        let command = "UID SEARCH CHARSET UTF-8 OR SUBJECT {6}\r\n仕事 FROM {6}\r\nDéjà";
        let pieces = |command: &str, literals| literal_pieces(command, literals).unwrap();
        assert_eq!(
            pieces(command, Literals::Synchronizing),
            (
                vec![
                    "UID SEARCH CHARSET UTF-8 OR SUBJECT {6}".to_owned(),
                    "仕事 FROM {6}".to_owned(),
                    "Déjà".to_owned()
                ],
                false
            )
        );
        assert_eq!(
            pieces(command, Literals::Any),
            (
                vec![
                    "UID SEARCH CHARSET UTF-8 OR SUBJECT {6+}\r\n仕事 FROM {6+}\r\nDéjà".to_owned()
                ],
                true
            )
        );
        // LITERAL- takes up to 4096 bytes without waiting.
        let long = "é".repeat(2049);
        let command =
            format!("UID SEARCH CHARSET UTF-8 TEXT {{6}}\r\n仕事 BODY {{4098}}\r\n{long}");
        assert_eq!(
            pieces(&command, Literals::UpTo4096),
            (
                vec![
                    "UID SEARCH CHARSET UTF-8 TEXT {6+}\r\n仕事 BODY {4098}".to_owned(),
                    long
                ],
                true
            )
        );
        assert_eq!(
            pieces("UID SEARCH TEXT \"a\"", Literals::Any),
            (vec!["UID SEARCH TEXT \"a\"".to_owned()], false)
        );
        // A literal's bytes are counted, never read as text.
        assert_eq!(
            pieces("UID SEARCH TEXT {7}\r\n{3}\r\nab", Literals::Synchronizing),
            (
                vec!["UID SEARCH TEXT {7}".to_owned(), "{3}\r\nab".to_owned()],
                false
            )
        );
        // A line break anywhere else would end the command early.
        for broken in [
            "UID SEARCH TEXT \"a\r\nb\"",
            "UID SEARCH TEXT \"a\nb\"",
            "UID SEARCH TEXT \"a\n\" {2}\r\nab",
            "UID SEARCH TEXT {9}\r\nshort",
            "UID SEARCH TEXT {+2}\r\nab",
            "UID SEARCH TEXT {1}\r\né",
        ] {
            assert_eq!(literal_pieces(broken, Literals::Any), None, "{broken:?}");
        }
    }

    /// A session signed in to a scripted server.
    pub(super) async fn scripted_session()
    -> (async_imap::Session<tokio::io::DuplexStream>, ScriptedServer) {
        let (client, mut server) = ScriptedServer::start();
        let script = tokio::spawn(async move {
            let tag = server.expect("LOGIN").await;
            server.send(&format!("{tag} OK signed in")).await;
            server
        });
        let Ok(session) = async_imap::Client::new(client)
            .login("user", "password")
            .await
        else {
            panic!("the server refused the sign-in");
        };
        (session, script.await.unwrap())
    }

    #[tokio::test]
    async fn a_search_sends_each_literal_when_the_server_asks_for_it() {
        use super::{Literals, uid_search_with_literals};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID SEARCH CHARSET UTF-8 OR SUBJECT {6}\r\n")
                .await;
            server.send("+ go ahead").await;
            assert_eq!(server.next_line().await.unwrap(), "仕事 FROM {6}\r\n");
            server.send("+ go ahead").await;
            assert_eq!(server.next_line().await.unwrap(), "Déjà\r\n");
            server.send("* 4 EXISTS").await;
            server.send("* SEARCH 3 7").await;
            server.send(&format!("{tag} OK done")).await;
        });
        let uids = uid_search_with_literals(
            &mut session,
            "CHARSET UTF-8 OR SUBJECT {6}\r\n仕事 FROM {6}\r\nDéjà",
            Literals::Synchronizing,
        )
        .await
        .unwrap();
        assert_eq!(uids, [3, 7]);
        script.await.unwrap();
    }

    #[tokio::test]
    async fn a_search_sends_literals_at_once_where_the_server_takes_them() {
        use super::{Literals, uid_search_with_literals};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID SEARCH CHARSET UTF-8 TEXT {6+}\r\n")
                .await;
            assert_eq!(server.next_line().await.unwrap(), "仕事\r\n");
            server.send("* SEARCH 2").await;
            server.send(&format!("{tag} OK done")).await;
        });
        let uids = uid_search_with_literals(
            &mut session,
            "CHARSET UTF-8 TEXT {6}\r\n仕事",
            Literals::Any,
        )
        .await
        .unwrap();
        assert_eq!(uids, [2]);
        script.await.unwrap();
    }

    /// A refusal instead of the go-ahead ends the search there: its literal
    /// never goes, so the server doesn't read it as the next command.
    #[tokio::test]
    async fn a_search_refused_before_its_literal_sends_no_more_of_it() {
        use super::{Literals, uid_search_with_literals};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID SEARCH CHARSET UTF-8 TEXT {6}\r\n").await;
            server
                .send(&format!("{tag} NO [BADCHARSET (US-ASCII)] Unknown charset"))
                .await;
            let tag = server.expect("NOOP").await;
            server.send(&format!("{tag} OK")).await;
        });
        let error = uid_search_with_literals(
            &mut session,
            "CHARSET UTF-8 TEXT {6}\r\n仕事",
            Literals::Synchronizing,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply) if reply.contains("[BADCHARSET]")),
            "{error:?}"
        );
        session.noop().await.unwrap();
        script.await.unwrap();
    }

    /// A BAD to a search whose literal went without waiting may leave the
    /// server reading that literal as a command, so the connection goes.
    #[tokio::test]
    async fn a_search_refused_after_its_literal_went_closes_the_connection() {
        use super::{Literals, uid_search_with_literals};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID SEARCH CHARSET utf-8 TEXT {6+}\r\n")
                .await;
            server
                .send(&format!("{tag} BAD [CLIENTBUG] Unknown charset"))
                .await;
        });
        let error = uid_search_with_literals(
            &mut session,
            "CHARSET utf-8 TEXT {6}\r\n仕事",
            Literals::Any,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&error, CoreError::Imap(message)
                if message.contains("BAD [CLIENTBUG] Unknown charset")
                    && message.ends_with("connection must close")),
            "{error:?}"
        );
        script.await.unwrap();
    }

    /// A NO or BAD to a search is the server turning it down, which says
    /// nothing of what the folder holds (#939). The connection stays in step.
    #[tokio::test]
    async fn a_refused_search_is_not_an_empty_folder() {
        use super::uid_search_checked;
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID SEARCH UNDELETED\r\n").await;
            server.send("* 3 EXISTS").await;
            server
                .send(&format!("{tag} NO [SERVERBUG] Internal error occurred"))
                .await;
            let tag = server.expect("UID SEARCH UID 9:* UNDELETED\r\n").await;
            server
                .send(&format!("{tag} BAD Command Argument Error. 11"))
                .await;
            let tag = server.expect("NOOP").await;
            server.send(&format!("{tag} OK")).await;
        });
        let error = uid_search_checked(&mut session, "UNDELETED")
            .await
            .unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply)
                if reply == "NO [SERVERBUG] Internal error occurred"),
            "{error:?}"
        );
        let error = uid_search_checked(&mut session, "UID 9:* UNDELETED")
            .await
            .unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply)
                if reply == "BAD Command Argument Error. 11"),
            "{error:?}"
        );
        session.noop().await.unwrap();
        script.await.unwrap();
    }

    /// A search gives each UID once and in order, however the server spreads
    /// them over its replies and whatever mailbox news comes between.
    #[tokio::test]
    async fn a_search_gives_each_uid_once_in_order() {
        use super::uid_search_checked;
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID SEARCH ALL\r\n").await;
            server.send("* SEARCH 9 3").await;
            server.send("* 4 EXISTS").await;
            server.send("* 2 FETCH (FLAGS (\\Seen))").await;
            server.send("* SEARCH 7 3").await;
            server.send(&format!("{tag} OK done")).await;
        });
        let uids = uid_search_checked(&mut session, "ALL").await.unwrap();
        assert_eq!(uids, [3, 7, 9]);
        script.await.unwrap();
    }

    /// A NO or BAD to a FETCH is the server turning it down, not a FETCH
    /// that found no more messages (#968). The connection stays in step.
    #[tokio::test]
    async fn a_refused_fetch_is_not_one_that_found_nothing() {
        use super::{command_error, uid_fetch_checked};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID FETCH 5:7 (UID FLAGS)\r\n").await;
            server.send("* 1 FETCH (UID 5 FLAGS (\\Seen))").await;
            server.send("* 3 FETCH (UID 7 FLAGS ())").await;
            server
                .send(&format!("{tag} NO [SERVERBUG] Internal error occurred"))
                .await;
            let tag = server.expect("UID FETCH 8 (UID FLAGS)\r\n").await;
            server
                .send(&format!("{tag} BAD Command Argument Error. 11"))
                .await;
            let tag = server.expect("NOOP").await;
            server.send(&format!("{tag} OK")).await;
        });
        let mut sent = Vec::new();
        let error = uid_fetch_checked(
            &mut session,
            "5:7",
            "(UID FLAGS)",
            command_error,
            |uid, _| sent.push(uid),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply)
                if reply == "NO [SERVERBUG] Internal error occurred"),
            "{error:?}"
        );
        assert_eq!(sent, [5, 7]);
        let error = uid_fetch_checked(&mut session, "8", "(UID FLAGS)", command_error, |_, _| {})
            .await
            .unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply)
                if reply == "BAD Command Argument Error. 11"),
            "{error:?}"
        );
        session.noop().await.unwrap();
        script.await.unwrap();
    }

    /// The headers a server sent before it cut a FETCH short, with a NO or
    /// by closing the session as Dovecot does for a message it can't read,
    /// are kept, and the end says which it was (#968).
    #[tokio::test]
    async fn a_header_fetch_keeps_what_came_before_it_was_cut_short() {
        use super::{FetchEnd, fetch_headers_inner};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect(
                    "UID FETCH 5:7 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (",
                )
                .await;
            server
                .send("* 1 FETCH (UID 5 FLAGS (\\Seen) BODY[HEADER.FIELDS (SUBJECT)] {15}")
                .await;
            server.send("Subject: Five\r\n)").await;
            server
                .send(&format!("{tag} NO [SERVERBUG] Internal error occurred"))
                .await;
            server.expect("UID FETCH 6:7 ").await;
            server.send("* 2 FETCH (UID 6 FLAGS ())").await;
            server
                .send("* BYE FETCH failed: Internal error occurred")
                .await;
        });
        let mut headers = Vec::new();
        let end = fetch_headers_inner(&mut session, "5:7", &[], &mut headers)
            .await
            .unwrap();
        assert_eq!(
            end,
            FetchEnd::Refused("NO [SERVERBUG] Internal error occurred".into())
        );
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].uid, 5);
        assert!(headers[0].flags.seen);
        assert_eq!(headers[0].header_bytes, b"Subject: Five\r\n");
        let mut headers = Vec::new();
        let end = fetch_headers_inner(&mut session, "6:7", &[], &mut headers)
            .await
            .unwrap();
        assert_eq!(
            end,
            FetchEnd::Closed("BYE FETCH failed: Internal error occurred".into())
        );
        assert_eq!(
            headers.iter().map(|header| header.uid).collect::<Vec<_>>(),
            [6]
        );
        script.await.unwrap();
    }

    /// Once it was asked for a mod-sequence, a server reports each message a
    /// STORE changes, which can take longer than one answer may. None of the
    /// reports is kept, and one that never comes still ends the wait.
    #[tokio::test(start_paused = true)]
    async fn a_store_reads_a_report_for_every_message() {
        use super::{CONTENT_TIMEOUT, store_flags_reading};
        let (mut session, mut server) = scripted_session().await;
        let each = Some(CONTENT_TIMEOUT);
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID STORE 1:900 +FLAGS.SILENT (\\Seen)\r\n")
                .await;
            for uid in 1..=300 {
                tokio::time::sleep(CONTENT_TIMEOUT / 10).await;
                server
                    .send(&format!("* {uid} FETCH (UID {uid} MODSEQ ({}))", uid + 9))
                    .await;
            }
            server
                .send(&format!("{tag} OK [HIGHESTMODSEQ 309] stored"))
                .await;
            let tag = server.expect("UID STORE 5 ").await;
            server
                .send(&format!("{tag} NO [CANNOT] Mailbox is read-only"))
                .await;
            server.expect("UID STORE 6 ").await;
            server.send("* 6 FETCH (UID 6 MODSEQ (310))").await;
            server
        });
        store_flags_reading(&mut session, "1:900", "\\Seen", true, each)
            .await
            .unwrap();
        assert!(session.unsolicited_responses.try_recv().is_err());
        let refused = store_flags_reading(&mut session, "5", "\\Seen", true, each).await;
        assert!(
            matches!(&refused, Err(CoreError::ImapRefused(reply)) if reply.contains("read-only")),
            "{refused:?}"
        );
        let lost = store_flags_reading(&mut session, "6", "\\Seen", true, each).await;
        assert!(matches!(lost, Err(CoreError::Imap(_))), "{lost:?}");
        drop(script.await.unwrap());
    }

    /// After another program changed many messages, that is a long answer.
    #[tokio::test(start_paused = true)]
    async fn flags_changed_since_a_number_have_time_for_each_answer() {
        use super::{ChangedFlags, METADATA_TIMEOUT};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID FETCH 1:900 (UID FLAGS) (CHANGEDSINCE 12)\r\n")
                .await;
            for uid in 1..=300 {
                tokio::time::sleep(METADATA_TIMEOUT / 10).await;
                let changed = format!("FETCH (UID {uid} FLAGS (\\Seen) MODSEQ ({}))", uid + 12);
                server.send(&format!("* {uid} {changed}")).await;
            }
            server.send("* 301 FETCH (UID 301 MODSEQ (900))").await;
            server.send(&format!("{tag} OK fetched")).await;
            server
        });
        let mut changed = ChangedFlags::ask(&mut session, "1:900", 12).await.unwrap();
        for (uids, count) in [(1..=200, 200), (201..=300, 100)] {
            let flags = changed.next(&mut session, 200).await.unwrap();
            assert_eq!(flags.len(), count);
            assert!(
                flags
                    .iter()
                    .all(|(uid, flags)| uids.contains(uid) && flags.seen)
            );
        }
        assert!(changed.next(&mut session, 200).await.unwrap().is_empty());
        drop(script.await.unwrap());
    }

    #[test]
    fn a_mod_sequence_of_zero_is_none() {
        use super::mod_sequence;
        assert_eq!(mod_sequence(0), None);
        assert_eq!(mod_sequence(715_194_045_007), Some(715_194_045_007));
        assert_eq!(mod_sequence(u64::MAX), None);
    }

    /// An EXPUNGE the server turns down leaves the messages in place, so it
    /// is an error rather than done (#968).
    #[tokio::test]
    async fn a_refused_expunge_is_not_done() {
        use super::{expunge_all_inner, uid_expunge_checked};
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID EXPUNGE 5\r\n").await;
            server
                .send(&format!("{tag} NO [CANNOT] Mailbox is read-only"))
                .await;
            let tag = server.expect("EXPUNGE\r\n").await;
            server
                .send(&format!("{tag} NO [SERVERBUG] Internal error occurred"))
                .await;
            let tag = server.expect("NOOP").await;
            server.send(&format!("{tag} OK")).await;
        });
        let error = uid_expunge_checked(&mut session, 5).await.unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply) if reply.contains("Mailbox is read-only")),
            "{error:?}"
        );
        let error = expunge_all_inner(&mut session).await.unwrap_err();
        assert!(
            matches!(&error, CoreError::ImapRefused(reply) if reply.contains("Internal error occurred")),
            "{error:?}"
        );
        session.noop().await.unwrap();
        script.await.unwrap();
    }

    /// What a move of the UID 5 without MOVE comes to on a server that answers
    /// each command this way.
    async fn legacy_move(
        steps: &'static [(&'static str, &'static [&'static str])],
    ) -> crate::error::Result<()> {
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            for (command, replies) in steps {
                let tag = server.expect(command).await;
                for reply in *replies {
                    server.send(&reply.replace("TAG", &tag)).await;
                }
            }
            let tag = server.expect("NOOP").await;
            server.send(&format!("{tag} OK")).await;
        });
        let offers = super::ServerCapabilities {
            uidplus: true,
            ..Default::default()
        };
        let moved = super::uid_move_inner(&mut session, offers, 5, "Archive").await;
        session.noop().await.unwrap();
        script.await.unwrap();
        moved
    }

    /// Some servers say OK to marking a message and don't.
    #[tokio::test]
    async fn a_legacy_move_whose_deleted_flag_is_ignored_is_not_done() {
        let moved = legacy_move(&[
            (
                "UID COPY 5 \"Archive\"\r\n",
                &["TAG OK [COPYUID 9 5 9] COPY completed"],
            ),
            (
                "UID STORE 5 +FLAGS.SILENT (\\Deleted)\r\n",
                &["TAG OK STORE completed"],
            ),
            ("UID EXPUNGE 5\r\n", &["TAG OK EXPUNGE completed"]),
            (
                "UID FETCH 5 (UID FLAGS)\r\n",
                &["* 1 FETCH (UID 5 FLAGS (\\Seen))", "TAG OK done"],
            ),
        ])
        .await;
        assert!(
            matches!(&moved, Err(CoreError::ImapRefused(reply)) if reply == super::KEPT),
            "{moved:?}"
        );
    }

    /// Nothing shows then that there is a copy, so the original isn't
    /// expunged.
    #[tokio::test]
    async fn a_legacy_move_without_copyuid_leaves_the_source_marked() {
        legacy_move(&[
            ("UID COPY 5 \"Archive\"\r\n", &["TAG OK COPY completed"]),
            (
                "UID STORE 5 +FLAGS.SILENT (\\Deleted)\r\n",
                &["TAG OK STORE completed"],
            ),
            (
                "UID FETCH 5 (UID FLAGS)\r\n",
                &["* 1 FETCH (UID 5 FLAGS (\\Deleted))", "TAG OK done"],
            ),
        ])
        .await
        .unwrap();
    }
}
