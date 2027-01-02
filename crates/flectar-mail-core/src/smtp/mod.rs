//! SMTP submission with password or XOAUTH2 sign-in. Connections are opened
//! here and handed to lettre's protocol client, so every security mode uses
//! the account's own TLS trust and one code path.

use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::error::{CoreError, Result};
use crate::models::{AccountConfig, AuthKind, ConnectionSecurity, LoginMethod};
use crate::net::{self, MailStream};
use lettre::address::Envelope;
use lettre::transport::smtp::{
    authentication::{Credentials, Mechanism},
    client::{AsyncSmtpConnection, AsyncTokioStream},
    commands::{Data, Mail, Rcpt},
    extension::{ClientId, Extension, MailBodyParameter, MailParameter},
    response::Severity,
};
use std::{
    fmt,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};

/// Bound for connecting, the greeting, STARTTLS, and sign-in. Exchange
/// Online can leave a throttled session open without completing one of these
/// phases; without a deadline a queued send would stay in flight forever.
/// The name the client gives in EHLO. The server records it in the Received
/// field every recipient sees (RFC 5321 section 4.4), so it is never the
/// device's own name.
const EHLO_DOMAIN: &str = "flectar.local";

const SMTP_TIMEOUT: Duration = Duration::from_secs(30);
/// A connection that moves no bytes for this long has stalled.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the reply to the end of a message may take. Until it comes the
/// server may have taken the message or not, so RFC 5321 section 4.5.3.2.6
/// asks clients to wait this long rather than time out and send it again.
pub(crate) const MESSAGE_REPLY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The message goes out in parts of this size, so the end of each part is a
/// point where the send can still stop without delivering anything.
const PART_BYTES: usize = 64 * 1024;

/// What a send does just before the end of its message goes out, such as
/// noting that from there the server may take it (see [`send_raw_before`]).
/// The end waits for it, and if it fails the end never goes out, so the
/// server discards the unfinished message.
pub type BeforeEnd = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

/// The send's limits, shared with the stream it writes through.
#[derive(Default)]
struct Gate {
    /// When the whole message must have gone out by. Past it the stream
    /// writes nothing more, so a message not yet finished never is, and the
    /// server discards it (RFC 5321 section 4.1.1.4).
    deadline: Option<Instant>,
    /// A write was turned away: at the deadline, or once `before_end`
    /// failed.
    refused: AtomicBool,
    /// The whole message went out and only its end-of-data marker follows:
    /// from here the server may take it, and its reply may take as long as
    /// [`MESSAGE_REPLY_TIMEOUT`].
    ended: AtomicBool,
    /// Something was written through the stream: until then the server's
    /// reply is its greeting, and answers no command.
    spoke: AtomicBool,
    /// The account's server timeout, which stretches the idle wait (#252).
    timeout: Duration,
    /// Runs before the end-of-data marker goes out; taken once it ran.
    before_end: std::sync::Mutex<Option<BeforeEnd>>,
    /// Why `before_end` failed, which stopped the message before its end.
    stopped: std::sync::Mutex<Option<CoreError>>,
}

impl Gate {
    fn until(
        deadline: Option<Instant>,
        timeout: Duration,
        before_end: Option<BeforeEnd>,
    ) -> Arc<Self> {
        Arc::new(Self {
            deadline,
            timeout,
            before_end: std::sync::Mutex::new(before_end),
            ..Self::default()
        })
    }

    fn idle_timeout(&self) -> Duration {
        let idle = net::timeouts::stretch(IDLE_TIMEOUT, self.timeout);
        if self.ended.load(Ordering::Acquire) {
            MESSAGE_REPLY_TIMEOUT.max(idle)
        } else {
            idle
        }
    }

    /// Run `before_end`, once, as the end-of-data marker is about to go
    /// out. Ready with false when it failed: then nothing more goes out.
    fn poll_before_end(&self, context: &mut Context<'_>) -> Poll<bool> {
        let mut before_end = self
            .before_end
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(note) = before_end.as_mut() {
            let result = ready!(note.as_mut().poll(context));
            *before_end = None;
            if let Err(error) = result {
                *self.stopped() = Some(error);
                self.refused.store(true, Ordering::Release);
            }
        }
        Poll::Ready(self.stopped().is_none())
    }

    fn stopped(&self) -> std::sync::MutexGuard<'_, Option<CoreError>> {
        self.stopped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub enum SmtpAuth {
    Password(String),
    XOAuth2(String),
    /// No sign-in, for a server that relays the mail of its network (#252).
    None,
}

/// How account `config` signs in to its SMTP server, with its OAuth token,
/// the SMTP server's own password or the account's, or not at all (#252).
pub(crate) async fn account_auth(
    ctx: &crate::sync::engine::SyncCtx,
    config: &AccountConfig,
) -> Result<SmtpAuth> {
    Ok(match config.auth_kind {
        AuthKind::Oauth2 => {
            SmtpAuth::XOAuth2(crate::sync::engine::access_token(ctx, config).await?)
        }
        AuthKind::Password if config.settings.connection.smtp_login == LoginMethod::None => {
            SmtpAuth::None
        }
        AuthKind::Password => SmtpAuth::Password(password(ctx.credentials.clone(), config).await?),
        AuthKind::Device => return Err(crate::sync::engine::device_sign_in_is_exchange_only()),
    })
}

/// The SMTP password of account `config`. That's the SMTP server's own when
/// it signs in with its own username and one is saved, else the account's.
pub(crate) async fn password(
    store: CredentialStoreHandle,
    config: &AccountConfig,
) -> Result<String> {
    if config.settings.connection.smtp_username.is_some() {
        match credentials::load_async(store.clone(), config.id, Slot::SmtpPassword).await {
            Ok(own) if !own.is_empty() => return Ok(own),
            Ok(_) => {}
            Err(error) if credentials::is_missing(&error) => {}
            // One that can't be read must not turn into the account's
            // password, sent to the SMTP server instead.
            Err(error) => return Err(error),
        }
    }
    credentials::load_async(store, config.id, Slot::Password).await
}

/// The stream lettre drives. After STARTTLS the server's greeting has been
/// consumed, so `greeting` replays one for lettre's post-upgrade EHLO. Reads
/// and writes fail once the connection has been idle for [`IDLE_TIMEOUT`],
/// or for [`MESSAGE_REPLY_TIMEOUT`] while the end of a message waits for its
/// reply, and writes stop at the [`Gate`]'s deadline.
struct SmtpStream {
    inner: MailStream,
    greeting: &'static [u8],
    idle: Pin<Box<Sleep>>,
    gate: Arc<Gate>,
}

impl SmtpStream {
    fn new(inner: MailStream, greeting: &'static [u8], gate: Arc<Gate>) -> Self {
        Self {
            inner,
            greeting,
            idle: Box::pin(tokio::time::sleep(gate.idle_timeout())),
            gate,
        }
    }

    /// Restart the idle deadline after progress, or fail once it passed.
    fn track<T>(
        &mut self,
        context: &mut Context<'_>,
        poll: Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        match poll {
            Poll::Ready(result) => {
                self.idle
                    .as_mut()
                    .reset(Instant::now() + self.gate.idle_timeout());
                Poll::Ready(result)
            }
            Poll::Pending => match self.idle.as_mut().poll(context) {
                Poll::Ready(()) => Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "SMTP connection timed out after {}s",
                        self.gate.idle_timeout().as_secs()
                    ),
                ))),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl fmt::Debug for SmtpStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SmtpStream")
            .field("encrypted", &self.inner.is_encrypted())
            .finish_non_exhaustive()
    }
}

impl AsyncRead for SmtpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if !this.greeting.is_empty() && buffer.remaining() != 0 {
            let length = this.greeting.len().min(buffer.remaining());
            buffer.put_slice(&this.greeting[..length]);
            this.greeting = &this.greeting[length..];
            return Poll::Ready(Ok(()));
        }
        let poll = Pin::new(&mut this.inner).poll_read(context, buffer);
        this.track(context, poll)
    }
}

impl AsyncWrite for SmtpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        this.gate.spoke.store(true, Ordering::Release);
        if this
            .gate
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            this.gate.refused.store(true, Ordering::Release);
            return Poll::Ready(Err(std::io::Error::other(
                "the time to send this message ended before it was complete",
            )));
        }
        // The end-of-data marker is next: what comes before it runs first.
        if this.gate.ended.load(Ordering::Acquire) && !ready!(this.gate.poll_before_end(context)) {
            return Poll::Ready(Err(std::io::Error::other(
                "the message was stopped before its end",
            )));
        }
        let poll = Pin::new(&mut this.inner).poll_write(context, buffer);
        this.track(context, poll)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_flush(context);
        this.track(context, poll)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

impl AsyncTokioStream for SmtpStream {
    fn peer_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.peer_addr()
    }
}

async fn read_smtp_response(stream: &mut TcpStream, stage: &str) -> Result<String> {
    const MAX_RESPONSE_BYTES: usize = 100_000;
    const MAX_LINE_BYTES: usize = 1_000;

    let mut response = Vec::new();
    loop {
        let line_start = response.len();
        loop {
            if response.len() >= MAX_RESPONSE_BYTES
                || response.len().saturating_sub(line_start) >= MAX_LINE_BYTES
            {
                return Err(CoreError::Smtp(format!(
                    "SMTP {stage} response was too large"
                )));
            }
            let mut byte = [0];
            stream
                .read_exact(&mut byte)
                .await
                .map_err(|error| CoreError::Smtp(format!("SMTP {stage}: {error}")))?;
            response.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }

        let line = &response[line_start..];
        if line.len() < 4 || !line[..3].iter().all(u8::is_ascii_digit) {
            return Err(CoreError::Smtp(format!(
                "SMTP {stage} returned an invalid response"
            )));
        }
        if line[3] == b' ' {
            return String::from_utf8(response)
                .map_err(|_| CoreError::Smtp(format!("SMTP {stage} was not valid UTF-8")));
        }
        if line[3] != b'-' {
            return Err(CoreError::Smtp(format!(
                "SMTP {stage} returned an invalid response"
            )));
        }
    }
}

fn expect_smtp_status(response: &str, expected: &str, stage: &str) -> Result<()> {
    if response.as_bytes().get(..3) == Some(expected.as_bytes()) {
        Ok(())
    } else {
        Err(CoreError::Smtp(format!(
            "SMTP {stage} failed: {}",
            response.trim_end()
        )))
    }
}

/// `error` after the command that it ended, as in "AUTH LOGIN: permanent
/// error (502): Unimplemented". It is the command's name alone, and for AUTH
/// its mechanism, which [`crate::log_words`] knows as well.
fn at_command(command: &str, error: &lettre::transport::smtp::Error) -> String {
    if command.is_empty() {
        return error.to_string();
    }
    format!("{command}: {error}")
}

/// TLS is negotiated before lettre sees the connection, so its errors are
/// protocol and sign-in failures. `command` is the one that failed, empty
/// before the first.
fn map_smtp_error(
    cfg: &AccountConfig,
    command: &str,
    error: &lettre::transport::smtp::Error,
) -> CoreError {
    let full = at_command(command, error);
    let reply = without_exchange_diagnostics(&full);
    if reply.len() < full.len() {
        // Only Microsoft can read the diagnostics, so only the log keeps them.
        tracing::warn!(account_id = cfg.id, reply = %full, "SMTP reply with Exchange diagnostics");
    }
    CoreError::Smtp(format!("{}:{}: {reply}", cfg.smtp_host, cfg.smtp_port))
}

/// `reply` without the diagnostics Exchange Online adds when it refuses a
/// message: its internal exception ("STOREDRV.Submission.Exception:..."),
/// hundreds of hex codes after "[BeginDiagnosticData]" and its server's
/// name. They run to thousands of characters and tell the person sending
/// nothing. The cause stays: the clause before the exception, as in
/// "5.2.252 SendAsDenied; megan@contoso.com not allowed to send as
/// sales@contoso.com", or the exception itself when the reply starts with
/// it, as Exchange's older "5.2.0 STOREDRV.Submission.Exception:
/// SendAsDeniedException.MapiExceptionSendAsDenied" does.
fn without_exchange_diagnostics(reply: &str) -> &str {
    let exception = reply.find("STOREDRV.").map(|start| {
        if reply[..start].trim_end().ends_with(';') {
            start
        } else {
            reply[start..]
                .find(';')
                .map_or(reply.len(), |end| start + end)
        }
    });
    let marker = ["[BeginDiagnosticData]", "[Hostname="]
        .into_iter()
        .filter_map(|marker| reply.find(marker))
        .min();
    match exception.into_iter().chain(marker).min() {
        Some(end) => reply[..end].trim_end_matches(|c: char| c.is_whitespace() || c == ';'),
        None => reply,
    }
}

/// A failed AUTH. Only this reply can reject credentials, and only with 535
/// (RFC 4954), the one reply K-9 Mail also treats as a wrong password, unless
/// the server says sign-ins are turned off ([`smtp_auth_turned_off`]). 454 is
/// a temporary failure, and 534 and 538 ask for a stronger mechanism or an
/// encrypted connection. Replies after sign-in, such as a refused sender,
/// are never about the password.
fn map_smtp_sign_in_error(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    mechanism: Option<Mechanism>,
    error: lettre::transport::smtp::Error,
) -> CoreError {
    let (host, port, user) = (&cfg.smtp_host, cfg.smtp_port, cfg.smtp_username());
    let command = mechanism.map_or_else(|| "AUTH".to_owned(), |name| format!("AUTH {name}"));
    let said = at_command(&command, &error);
    match error.status().map(u16::from) {
        // Only this AUTH reply can trigger the Microsoft fallback. A reply
        // quoting the same code during RCPT or DATA must never switch transports.
        Some(535)
            if matches!(auth, SmtpAuth::XOAuth2(_))
                && crate::graph_send::applies(cfg)
                && std::error::Error::source(&error).is_some_and(|reply| {
                    reply.to_string().split_ascii_whitespace().next() == Some("5.7.139")
                }) =>
        {
            CoreError::SmtpAuthPolicy {
                detail: format!("{host} refused Authenticated SMTP ({said})"),
                refresh: !smtp_auth_turned_off(&error),
            }
        }
        // Not an Auth error, which holds a send until the account signs in
        // again. The 535 in its text fails the send for good instead.
        Some(535) if smtp_auth_turned_off(&error) => {
            CoreError::Smtp(match cfg.shared_mailbox_owner() {
                // The reply comes before the sender is named, so it's about
                // the account that signs in: a shared mailbox's Outlook
                // account.
                Some(owner) => format!(
                    "{host} has Authenticated SMTP turned off for {owner}, the account this shared mailbox sends through, so apps can't send mail from either. An administrator can turn it on for {owner} ({said})"
                ),
                None => format!(
                    "{host} has Authenticated SMTP turned off for this mailbox, so apps can't send mail from it. An administrator can turn it on for the mailbox ({said})"
                ),
            })
        }
        Some(535) => CoreError::Auth(match auth {
            SmtpAuth::Password(_) | SmtpAuth::None => {
                format!("{host} rejected the username {user} or its password ({said})")
            }
            SmtpAuth::XOAuth2(_) => {
                format!(
                    "{host} rejected the OAuth sign-in for {} ({said})",
                    cfg.smtp_oauth_username()
                )
            }
        }),
        // Google asks for an app password with it, for which no other sign-in
        // method helps. As with any 534, the send fails for good.
        Some(534) if crate::names_app_password(&error.to_string()) => CoreError::Smtp(format!(
            "{host} rejected the username {user} or its password ({said})"
        )),
        Some(534) => CoreError::Smtp(format!(
            "{host}:{port} requires a stronger sign-in method than this account uses ({said})"
        )),
        Some(538) => CoreError::Smtp(format!(
            "{host}:{port} accepts this sign-in only over an encrypted connection ({said}). Choose STARTTLS or SSL/TLS."
        )),
        Some(_) if error.is_transient() => CoreError::Smtp(format!(
            "{host}:{port} can't check sign-ins right now ({said})"
        )),
        _ => map_smtp_error(cfg, &command, &error),
    }
}

/// Exchange Online also answers 535 when SMTP AUTH is turned off for the
/// mailbox or its whole organization, the default for organizations created
/// after January 2020: "5.7.139 Authentication unsuccessful,
/// SmtpClientAuthentication is disabled for the Tenant" (or "for the
/// Mailbox"). Signing in again, with a new password or token, can't change
/// that.
fn smtp_auth_turned_off(error: &lettre::transport::smtp::Error) -> bool {
    error
        .to_string()
        .to_ascii_lowercase()
        .contains("smtpclientauthentication is disabled")
}

/// What `auth` signs in with, and the mechanisms the account allows, in
/// order of preference. `None` signs in not at all.
fn smtp_auth(auth: &SmtpAuth, cfg: &AccountConfig) -> Option<(Credentials, Vec<Mechanism>)> {
    match auth {
        SmtpAuth::Password(password) => Some((
            Credentials::new(cfg.smtp_username().to_owned(), password.clone()),
            match cfg.settings.connection.smtp_login {
                LoginMethod::Plain => vec![Mechanism::Plain],
                LoginMethod::Login => vec![Mechanism::Login],
                LoginMethod::Automatic | LoginMethod::None => {
                    vec![Mechanism::Plain, Mechanism::Login]
                }
            },
        )),
        SmtpAuth::XOAuth2(token) => Some((
            Credentials::new(cfg.smtp_oauth_username().to_owned(), token.clone()),
            vec![Mechanism::Xoauth2],
        )),
        SmtpAuth::None => None,
    }
}

async fn tls_handshake(cfg: &AccountConfig, tcp: TcpStream) -> Result<MailStream> {
    let connection = &cfg.settings.connection;
    let connector = net::tls::connector(
        &connection.trusted_certificate_pem,
        &connection.certificate_exceptions,
        &connection.dhe_servers,
        &cfg.smtp_host,
        cfg.smtp_port,
    )?;
    let tls = net::tls::handshake(&connector, tcp, &cfg.smtp_host)
        .await
        .map_err(|error| {
            net::tls::handshake_error("SMTP", &cfg.smtp_host, cfg.smtp_port, &error)
        })?;
    Ok(MailStream::Tls(Box::new(tls)))
}

/// Upgrade with STARTTLS before lettre takes over. A server that does not
/// offer the upgrade is never sent credentials.
async fn start_tls(cfg: &AccountConfig, mut tcp: TcpStream) -> Result<MailStream> {
    let greeting = read_smtp_response(&mut tcp, "greeting").await?;
    expect_smtp_status(&greeting, "220", "greeting")?;
    tcp.write_all(format!("EHLO {EHLO_DOMAIN}\r\n").as_bytes())
        .await
        .map_err(|error| CoreError::Smtp(format!("SMTP EHLO: {error}")))?;
    let capabilities = read_smtp_response(&mut tcp, "EHLO").await?;
    expect_smtp_status(&capabilities, "250", "EHLO")?;
    if !capabilities.lines().any(|line| {
        line.get(4..)
            .and_then(|text| text.split_ascii_whitespace().next())
            .is_some_and(|capability| capability.eq_ignore_ascii_case("STARTTLS"))
    }) {
        return Err(CoreError::Tls(format!(
            "SMTP {}:{} does not advertise STARTTLS",
            cfg.smtp_host, cfg.smtp_port
        )));
    }
    tcp.write_all(b"STARTTLS\r\n")
        .await
        .map_err(|error| CoreError::Smtp(format!("SMTP STARTTLS: {error}")))?;
    let response = read_smtp_response(&mut tcp, "STARTTLS").await?;
    expect_smtp_status(&response, "220", "STARTTLS")?;
    tls_handshake(cfg, tcp).await
}

/// Open an authenticated SMTP session as the account's security requires.
async fn connect(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    gate: Arc<Gate>,
) -> Result<AsyncSmtpConnection> {
    let security = cfg.settings.connection.smtp_security;
    if !security.is_encrypted() && matches!(auth, SmtpAuth::XOAuth2(_)) {
        return Err(CoreError::Tls(
            "OAuth sign-in needs an encrypted connection.".into(),
        ));
    }
    let timeout = net::timeouts::stretch(SMTP_TIMEOUT, cfg.settings.connection.server_timeout());
    let deadline = tokio::time::Instant::now() + timeout;
    let timed_out = || {
        CoreError::Smtp(format!(
            "SMTP {}:{} connection timed out after {}s",
            cfg.smtp_host,
            cfg.smtp_port,
            timeout.as_secs()
        ))
    };
    let scheme = if security == ConnectionSecurity::Tls {
        "smtps"
    } else {
        "smtp"
    };
    let tcp = tokio::time::timeout_at(
        deadline,
        net::proxy::connect_for(cfg.proxy_owner(), scheme, &cfg.smtp_host, cfg.smtp_port),
    )
    .await
    .map_err(|_| CoreError::NotConnected(Box::new(timed_out())))?
    .map_err(|error| {
        let told = CoreError::Smtp(format!(
            "could not connect to {}:{}: {error}",
            cfg.smtp_host, cfg.smtp_port
        ));
        net::proxy::not_connected(&error, told)
    })?;
    let sign_in = async {
        let (stream, greeting) = match security {
            ConnectionSecurity::Tls => (tls_handshake(cfg, tcp).await?, b"".as_slice()),
            ConnectionSecurity::Starttls => (
                start_tls(cfg, tcp).await?,
                b"220 Flectar STARTTLS ready\r\n".as_slice(),
            ),
            ConnectionSecurity::None => (MailStream::Plain(tcp), b"".as_slice()),
        };
        let encrypted = stream.is_encrypted();
        let mut connection = AsyncSmtpConnection::connect_with_transport(
            Box::new(SmtpStream::new(stream, greeting, Arc::clone(&gate))),
            &ClientId::Domain(EHLO_DOMAIN.to_owned()),
        )
        .await
        .map_err(|error| {
            let greeted = gate.spoke.load(Ordering::Acquire);
            map_smtp_error(cfg, if greeted { "EHLO" } else { "" }, &error)
        })?;
        let Some((credentials, mechanisms)) = smtp_auth(auth, cfg) else {
            return Ok(connection);
        };
        let offers =
            |mechanism: &Mechanism| connection.server_info().supports_auth_mechanism(*mechanism);
        if matches!(auth, SmtpAuth::Password(_)) && !mechanisms.iter().any(offers) {
            let offers_password = [Mechanism::Plain, Mechanism::Login].iter().any(offers);
            let (host, port) = (&cfg.smtp_host, cfg.smtp_port);
            let message = if offers_password {
                format!(
                    "{host}:{port} doesn't offer {} sign-in. Choose another sign-in method.",
                    mechanisms[0]
                )
            } else if !encrypted {
                // Servers commonly offer sign-in only after STARTTLS. Say so
                // instead of reporting a failed sign-in.
                format!(
                    "{host}:{port} accepts passwords only over an encrypted connection. Choose STARTTLS or SSL/TLS."
                )
            } else {
                format!(
                    "{host}:{port} offers no sign-in with a password. If it sends mail without one, choose No sign-in."
                )
            };
            connection.abort().await;
            return Err(CoreError::Smtp(message));
        }
        let mechanism = connection.server_info().get_auth_mechanism(&mechanisms);
        connection
            .auth(&mechanisms, &credentials)
            .await
            .map_err(|error| map_smtp_sign_in_error(cfg, auth, mechanism, error))?;
        Ok(connection)
    };

    tokio::time::timeout_at(deadline, sign_in)
        .await
        .map_err(|_| timed_out())?
}

/// Send a fully built RFC 5322 message.
pub async fn send_raw(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    from: &str,
    recipients: &[String],
    raw: &[u8],
) -> Result<()> {
    send_raw_from(cfg, auth, Some(from), recipients, raw).await
}

/// Send a fully built message that must have gone out by `deadline`, in
/// milliseconds since the epoch on this device's clock. A message not
/// complete by then is never finished, so it doesn't go out: another of the
/// user's devices may then send it without delivering a second copy.
/// `before_end` runs just before the end of the message goes out, from
/// where the server may take it.
pub async fn send_raw_before(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    from: &str,
    recipients: &[String],
    raw: &[u8],
    deadline: Option<i64>,
    before_end: BeforeEnd,
) -> Result<()> {
    let deadline = deadline.map(|deadline| {
        let left = deadline.saturating_sub(crate::models::now_ms()).max(0);
        Instant::now() + Duration::from_millis(u64::try_from(left).unwrap_or(0))
    });
    let timeout = cfg.settings.connection.server_timeout();
    let gate = Gate::until(deadline, timeout, Some(before_end));
    send_message(cfg, auth, Some(from), recipients, raw, gate).await
}

/// Send a fully built message with `from` as the envelope sender, or the
/// null one (`MAIL FROM:<>`) that notifications such as read receipts use,
/// so nothing answers them in turn.
pub async fn send_raw_from(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    from: Option<&str>,
    recipients: &[String],
    raw: &[u8],
) -> Result<()> {
    let gate = Gate::until(None, cfg.settings.connection.server_timeout(), None);
    send_message(cfg, auth, from, recipients, raw, gate).await
}

async fn send_message(
    cfg: &AccountConfig,
    auth: &SmtpAuth,
    from: Option<&str>,
    recipients: &[String],
    raw: &[u8],
    gate: Arc<Gate>,
) -> Result<()> {
    let from_addr = from
        .map(|from| {
            from.parse()
                .map_err(|e| CoreError::Smtp(format!("bad from address: {e}")))
        })
        .transpose()?;
    let mut tos = Vec::with_capacity(recipients.len());
    for r in recipients {
        tos.push(
            r.parse()
                .map_err(|e| CoreError::Smtp(format!("bad recipient {r}: {e}")))?,
        );
    }
    let envelope = Envelope::new(from_addr, tos)
        .map_err(|e| CoreError::Smtp(format!("Invalid message envelope: {e}")))?;

    tracing::debug!(
        host = %cfg.smtp_host,
        port = cfg.smtp_port,
        auth = match auth {
            SmtpAuth::Password(_) => "password",
            SmtpAuth::XOAuth2(_) => "xoauth2",
            SmtpAuth::None => "none",
        },
        bytes = raw.len(),
        recipients = recipients.len(),
        "smtp send_raw: connecting to relay",
    );
    let message = crate::mail_security::without_bcc_for_delivery(raw)?;
    let mut connection = connect(cfg, auth, Arc::clone(&gate)).await?;
    submit(cfg, &mut connection, &envelope, &message, &gate).await?;
    // The message is accepted; a failed QUIT changes nothing about that.
    connection.quit().await.ok();
    Ok(())
}

/// The message in parts, noting when the last one has gone out.
struct Parts<'a> {
    rest: &'a [u8],
    gate: &'a Gate,
}

impl<'a> Iterator for Parts<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        if self.rest.is_empty() {
            self.gate.ended.store(true, Ordering::Release);
            return None;
        }
        let (part, rest) = self.rest.split_at(self.rest.len().min(PART_BYTES));
        self.rest = rest;
        Some(part)
    }
}

/// Hand one message to the server, step by step, so a failure tells whether
/// the server can have taken it. Up to the end-of-data marker it can't: a
/// refused command, a dropped connection or a stop at the deadline all leave
/// the transaction unfinished, which RFC 5321 has the server discard, and so
/// does a refusing reply at the end. Only a reply that never comes after the
/// marker leaves it open (RFC 5321 section 4.5.3.2.6); that is
/// [`CoreError::SendUncertain`], which must not be retried as if nothing went
/// out. The marker goes out only once the gate's `before_end` ran.
async fn submit(
    cfg: &AccountConfig,
    connection: &mut AsyncSmtpConnection,
    envelope: &Envelope,
    message: &[u8],
    gate: &Gate,
) -> Result<()> {
    let not_sent = |command, error| map_smtp_error(cfg, command, &error);
    let mut options = Vec::new();
    // As lettre's own send: SMTPUTF8 (RFC 6531) for addresses beyond ASCII,
    // 8BITMIME (RFC 6152) for content beyond it.
    if envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .any(|address| !AsRef::<str>::as_ref(address).is_ascii())
    {
        if !connection
            .server_info()
            .supports_feature(Extension::SmtpUtfEight)
        {
            connection.abort().await;
            return Err(CoreError::Smtp(format!(
                "{}:{} doesn't accept addresses beyond ASCII (no SMTPUTF8)",
                cfg.smtp_host, cfg.smtp_port
            )));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    // A server that takes only 7-bit content gets the parts beyond ASCII in
    // base64 instead, as a relay would send them on (RFC 6152).
    let seven_bit;
    let mut message = message;
    if !message.is_ascii()
        && !connection
            .server_info()
            .supports_feature(Extension::EightBitMime)
        && let Some(converted) = crate::mime::seven_bit(message)
    {
        seven_bit = converted;
        message = &seven_bit;
    }
    if !message.is_ascii() {
        if !connection
            .server_info()
            .supports_feature(Extension::EightBitMime)
        {
            connection.abort().await;
            return Err(CoreError::Smtp(format!(
                "{}:{} doesn't accept 8-bit content (no 8BITMIME)",
                cfg.smtp_host, cfg.smtp_port
            )));
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    if let Err(error) = connection
        .command(Mail::new(envelope.from().cloned(), options))
        .await
    {
        connection.abort().await;
        return Err(not_sent("MAIL FROM", error));
    }
    for recipient in envelope.to() {
        if let Err(error) = connection
            .command(Rcpt::new(recipient.clone(), vec![]))
            .await
        {
            connection.abort().await;
            return Err(not_sent("RCPT TO", error));
        }
    }
    match connection.command(Data).await {
        Ok(reply) if reply.code().severity == Severity::PositiveIntermediate => {}
        Ok(reply) => {
            connection.abort().await;
            return Err(CoreError::Smtp(format!(
                "{}:{} answered DATA with {}",
                cfg.smtp_host,
                cfg.smtp_port,
                reply.code()
            )));
        }
        Err(error) => {
            connection.abort().await;
            return Err(not_sent("DATA", error));
        }
    }
    let parts = Parts {
        rest: message,
        gate,
    };
    let uncertain = |what: String| {
        CoreError::SendUncertain(format!(
            "{}:{} may have accepted the message, but {what}; check Sent before sending it again",
            cfg.smtp_host, cfg.smtp_port
        ))
    };
    match connection.message_iter(parts).await {
        Ok(reply) if reply.code().severity == Severity::PositiveCompletion => Ok(()),
        Ok(reply) => Err(uncertain(format!("it answered with {}", reply.code()))),
        // The message never went out whole, or its end never did.
        Err(error)
            if !gate.ended.load(Ordering::Acquire) || gate.refused.load(Ordering::Acquire) =>
        {
            connection.abort().await;
            Err(gate
                .stopped()
                .take()
                .unwrap_or_else(|| not_sent("DATA", error)))
        }
        // The server refused the finished message.
        Err(error) if error.is_transient() || error.is_permanent() => Err(not_sent("DATA", error)),
        Err(error) => Err(uncertain(format!("its reply was lost ({error})"))),
    }
}

/// Connects and signs in as sending does, for test_connection. Every reply up
/// to there has been read, so nothing is asked after it: NOOP would only say
/// again that the server answers, and some servers don't know it.
pub async fn test_connection(cfg: &AccountConfig, auth: &SmtpAuth) -> Result<()> {
    let gate = Gate::until(None, cfg.settings.connection.server_timeout(), None);
    let mut connection = connect(cfg, auth, gate).await?;
    connection.quit().await.ok();
    Ok(())
}

#[cfg(test)]
mod tests;
