//! POP3 accounts. One worker per account downloads new mail into the local
//! Inbox and completes every other action on this device.
//!
//! A session holds the server's lock on the mailbox, so sessions stay short
//! and other mail apps get their turn. A session ends with QUIT only after
//! everything it retrieved is on stable storage, because QUIT lets a server
//! that expires retrieved mail (EXPIRE 0) delete it, and removes the mail the
//! account's setting no longer keeps on the server. Anything that goes wrong
//! before then drops the connection instead, which leaves the mailbox as it
//! was.

use super::body_failures::{self, BodyFailure};
use super::engine::{
    PriorityFetchCmd, RestoreRequest, SyncCmd, SyncCtx, caught_up, check_interval,
    current_settings, set_state, set_state_error, set_throttled, wait_for_turn,
};
use super::ingest::{self, Delivery, Importer};
use super::pacing::{self, Pause, Wait};
use crate::accounts::credentials::{self, Slot};
use crate::db::repo::{
    self,
    pop3::{KnownUidl, UidlState},
};
use crate::error::{CoreError, LimitKind, Result};
use crate::events::CoreEvent;
use crate::mime::ParsedBody;
use crate::models::{
    AccountConfig, AccountSettings, ConnectionSecurity, KeepOnServer, LoginMethod, MailHistory,
    now_ms, roles,
};
use crate::pop3::{self, SignInRefusal};
use crate::waiting::large_step;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

/// The longest one session downloads before it lets go of the mailbox.
const SESSION_BUDGET: Duration = Duration::from_secs(90);
/// The most messages one session downloads.
const SESSION_MESSAGES: usize = 250;
/// The most messages one session removes from the server, and the longest
/// it spends on that after downloading.
const SESSION_REMOVALS: usize = 500;
const REMOVAL_BUDGET: Duration = Duration::from_secs(30);
/// How soon the next session continues work that reached a budget: as long
/// as the last one held the mailbox, within these bounds, so that other mail
/// apps get as much of it.
const SHORTEST_PAUSE: Duration = Duration::from_secs(2);
const LONGEST_PAUSE: Duration = Duration::from_secs(15);
/// Messages downloaded and stored as a group, at most, and header sections
/// read at once to date them against the mail history.
const GROUP_MESSAGES: usize = 32;
/// Message bytes in a group, and asked for ahead, unless a single message is
/// larger.
const GROUP_BYTES: u64 = 1024 * 1024;
/// New mail is shown before the session waits for a message larger than this.
const LARGE_MESSAGE: u64 = 128 * 1024;
/// How long the first message of a group waits for the others.
const GROUP_WAIT: Duration = Duration::from_secs(2);
/// How long a mailbox that looks unchanged goes without a complete listing.
const LISTING_EVERY: Duration = Duration::from_secs(60 * 60);
const MAX_HEADER_BYTES: usize = 256 * 1024;
/// A sign-in refused without a reason is tried once more this much later
/// before the password is in doubt.
const UNEXPLAINED_RETRY: Duration = Duration::from_secs(60);
/// A message the server refused to send is tried again after this, doubling
/// with each refusal up to a day.
const REFUSED_RETRY_MS: i64 = 15 * 60 * 1000;
const MAX_REFUSED_RETRY_MS: i64 = 24 * 60 * 60 * 1000;
pub(crate) const MISSING_ORIGINAL: &str = "the original of this message is missing from this device, and the mail server no longer has it";

/// Everything a POP3 account worker listens to.
pub(crate) struct Inputs {
    pub commands: mpsc::Receiver<SyncCmd>,
    pub reads: mpsc::Receiver<PriorityFetchCmd>,
    pub restores: mpsc::Receiver<RestoreRequest>,
    pub settings: watch::Receiver<AccountSettings>,
}

pub(crate) async fn run(ctx: SyncCtx, mut config: AccountConfig, mut inputs: Inputs) {
    let account_id = config.id;
    let mut waiters: Vec<oneshot::Sender<std::result::Result<(), String>>> = Vec::new();
    // None while the server refuses the password, when only a manual check
    // or a password change tries again, and for an account that checks only
    // when asked.
    let mut next_sync = Some(Instant::now());
    let mut refused = false;
    // Waits after failures, and while the server can't be used for now.
    let mut retry = pacing::Retry::default();
    let mut unexplained_refusal = false;
    let mut seen = Seen::default();
    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, account_id, &mut inputs.commands, &mut waiters).await {
        return;
    }
    loop {
        if let Err(error) = large_step(super::complete_device_actions(&ctx, account_id)).await {
            tracing::warn!(account_id, %error, "completing local POP3 actions failed");
        }
        if next_sync.is_some_and(|at| at <= Instant::now()) {
            let started = now_ms();
            // A change of the settings also asks for a check, which the wait
            // below can take first. The session must not use the old ones: a
            // server can make the next session wait (LOGIN-DELAY).
            config.settings = current_settings(&ctx, account_id, &mut inputs.settings).await;
            // The next check as the account's settings say, varied a little
            // so accounts don't check together.
            let interval = check_interval(&ctx.db, &config.settings).await;
            let next_check = || interval.map(|interval| Instant::now() + pacing::varied(interval));
            next_sync = match large_step(sync(&ctx, &config, &mut seen)).await {
                Ok(synced) => {
                    retry.reset();
                    refused = false;
                    unexplained_refusal = false;
                    // The window shows both once the account rests.
                    if matches!(synced, Synced::Complete) {
                        caught_up(&ctx, account_id, started).await;
                    }
                    set_state(&ctx, account_id, "idle").await;
                    ctx.bus.emit(CoreEvent::NetworkState { online: true });
                    match synced {
                        Synced::Complete => {
                            finish(&mut waiters, Ok(()));
                            next_check()
                        }
                        Synced::Partial { held } => {
                            finish(&mut waiters, Ok(()));
                            Some(Instant::now() + held.clamp(SHORTEST_PAUSE, LONGEST_PAUSE))
                        }
                        Synced::NotBefore(at) => {
                            finish(&mut waiters, Err(wait_message(at)));
                            Some(instant_at(at))
                        }
                    }
                }
                Err(Failure::Unexplained(message)) if !unexplained_refusal => {
                    unexplained_refusal = true;
                    set_state_error(&ctx, account_id, "offline", &message).await;
                    finish(&mut waiters, Err(message));
                    Some(Instant::now() + UNEXPLAINED_RETRY)
                }
                Err(Failure::Credentials(message) | Failure::Unexplained(message)) => {
                    tracing::warn!(account_id, error = %message, "POP3 sign-in refused");
                    refused = true;
                    set_state(&ctx, account_id, "needs_reauth").await;
                    finish(&mut waiters, Err(message));
                    None
                }
                Err(Failure::Busy(message, kind)) => {
                    // The server can't be used for now. The wait grows while
                    // that lasts, and a check someone asks for doesn't wait
                    // for its end.
                    let limit = CoreError::RateLimited {
                        service: config.incoming_host.clone(),
                        kind,
                        retry_after: None,
                        detail: message.clone(),
                    };
                    let wait = Wait {
                        duration: retry
                            .failed(&limit)
                            .saturating_duration_since(Instant::now()),
                        named: false,
                        limited: true,
                    };
                    let pause = Pause::after(wait, message.clone());
                    set_throttled(&ctx, account_id, &pause).await;
                    finish(&mut waiters, Err(message));
                    Some(pause.until)
                }
                Err(Failure::Other(error)) => {
                    tracing::warn!(account_id, %error, "POP3 sync failed");
                    let message = error.to_string();
                    set_state_error(&ctx, account_id, "offline", &message).await;
                    ctx.bus.emit(CoreEvent::NetworkState { online: false });
                    finish(&mut waiters, Err(message));
                    // Never later than the next check would be.
                    let due = retry.failed(&error);
                    Some(next_check().map_or(due, |check| check.min(due)))
                }
            };
            next_sync = respect_login_delay(&ctx, account_id, next_sync).await;
        }

        let wake = async {
            match next_sync {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            command = inputs.commands.recv() => match command {
                None | Some(SyncCmd::Shutdown) => return,
                Some(SyncCmd::SyncNow { complete }) => {
                    waiters.extend(complete);
                    next_sync = Some(next_sync.map_or_else(Instant::now, |at| retry.sooner(at)));
                }
                // An account whose password was refused, or that checks only
                // when asked, goes on waiting. Each check opens a connection
                // of its own.
                Some(SyncCmd::NetworkBack) => {
                    if !refused && let Some(at) = next_sync {
                        next_sync = Some(retry.sooner(at));
                        next_sync = respect_login_delay(&ctx, account_id, next_sync).await;
                    }
                }
                // Bodies are stored with each message.
                Some(SyncCmd::RunActions | SyncCmd::FetchBody { .. }) => {}
            },
            read = inputs.reads.recv() => match read {
                None => return,
                Some(PriorityFetchCmd::Body(message_id)) => {
                    if let Err(error) = large_step(read_body(&ctx, &config, message_id)).await {
                        tracing::warn!(account_id, message_id, %error, "a POP3 message's body could not be read");
                        let failure = BodyFailure::of(&error);
                        body_failures::release_all(&ctx, account_id, [message_id], failure).await;
                    }
                }
                Some(PriorityFetchCmd::Attachment { complete, .. }) => {
                    let _ = complete.send(Err(
                        "attachments of POP3 mail are read from the stored message".into(),
                    ));
                }
                // POP3 has no search: the core doesn't ask.
                Some(PriorityFetchCmd::Search { complete, .. }) => {
                    let _ = complete.send(Err("POP3 servers can't search".into()));
                }
            },
            request = inputs.restores.recv() => match request {
                None => return,
                Some(request) => {
                    let result = restore(&ctx, &config, request.message_id)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = request.complete.send(result);
                }
            },
            changed = inputs.settings.changed() => {
                if changed.is_err() {
                    return;
                }
                config.settings = inputs.settings.borrow_and_update().clone();
                if !refused {
                    next_sync = Some(next_sync.map_or_else(Instant::now, |at| retry.sooner(at)));
                }
            },
            () = wake => {}
        }
    }
}

fn finish(
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    result: std::result::Result<(), String>,
) {
    for waiter in waiters.drain(..) {
        let _ = waiter.send(result.clone());
    }
}

fn instant_at(at_ms: i64) -> Instant {
    Instant::now() + Duration::from_millis(u64::try_from(at_ms - now_ms()).unwrap_or(0))
}

fn wait_message(at_ms: i64) -> String {
    let minutes = u64::try_from(at_ms - now_ms())
        .unwrap_or(0)
        .div_ceil(60_000)
        .max(1);
    format!("the mail server allows checking for mail again in {minutes} min")
}

/// Never plan a sign-in before the server's minimum time between sign-ins
/// (RFC 2449 LOGIN-DELAY) has passed.
async fn respect_login_delay(
    ctx: &SyncCtx,
    account_id: i64,
    next_sync: Option<Instant>,
) -> Option<Instant> {
    let next_sync = next_sync?;
    let allowed = ctx
        .db
        .read(move |conn| repo::pop3::sync_state(conn, account_id))
        .await
        .ok()
        .and_then(|state| state.next_sign_in_at());
    Some(match allowed {
        Some(at) => next_sync.max(instant_at(at)),
        None => next_sync,
    })
}

/// Finish queued actions. For mail on this device nothing waits on a server.
/// What a failed sign-in or session means for the account.
#[derive(Debug)]
enum Failure {
    /// The server refused the password, or it can't be sent.
    Credentials(String),
    /// The server refused without saying why, which may be the password.
    Unexplained(String),
    /// The server works but can't be used right now.
    Busy(String, LimitKind),
    Other(CoreError),
}

impl From<CoreError> for Failure {
    fn from(error: CoreError) -> Self {
        Self::Other(error)
    }
}

impl Failure {
    /// The error for callers that can't retry a sign-in later, such as
    /// account setup.
    fn into_error(self) -> CoreError {
        match self {
            Self::Credentials(message) | Self::Unexplained(message) => CoreError::Auth(message),
            Self::Busy(message, _) => CoreError::Pop3(message),
            Self::Other(error) => error,
        }
    }
}

fn failure(config: &AccountConfig, error: pop3::Error) -> Failure {
    let host = &config.incoming_host;
    let port = config.incoming_port;
    match error {
        pop3::Error::SignIn { refusal, ref text } => {
            let message = format!("POP3 sign-in to {host} as {}: {error}", config.username);
            // Too many connections or requests, such as Dovecot's "Maximum
            // number of connections from user+IP exceeded", isn't the
            // password, whatever code comes with it.
            if let Some(kind) = LimitKind::in_text(text)
                && !matches!(refusal, SignInRefusal::Credentials)
            {
                return Failure::Busy(format!("{message}; checking again later"), kind);
            }
            match refusal {
                SignInRefusal::Credentials => Failure::Credentials(message),
                SignInRefusal::Unspecified => Failure::Unexplained(message),
                SignInRefusal::InUse => Failure::Busy(
                    format!("another app is using the mailbox on {host}; checking again later"),
                    LimitKind::Busy,
                ),
                SignInRefusal::LoginDelay => Failure::Busy(
                    format!("{host} limits how often mail can be checked; checking again later"),
                    LimitKind::LoginDelay,
                ),
                SignInRefusal::Temporary => Failure::Other(CoreError::Pop3(message)),
                SignInRefusal::Permanent => Failure::Other(CoreError::Pop3(format!(
                    "{message}. Contact your mail provider."
                ))),
            }
        }
        pop3::Error::UnsendableCredentials => Failure::Credentials(error.to_string()),
        pop3::Error::NoPasswordSignIn => Failure::Other(CoreError::Pop3(
            match config.settings.connection.incoming_security {
                ConnectionSecurity::None => format!(
                    "{host} accepts passwords only over an encrypted connection. Choose STARTTLS or SSL/TLS."
                ),
                ConnectionSecurity::Tls | ConnectionSecurity::Starttls => {
                    format!("{host} accepts no password sign-in")
                }
            },
        )),
        pop3::Error::MethodNotOffered => Failure::Other(CoreError::Pop3(format!(
            "{host} doesn't offer {} sign-in without encryption. Choose STARTTLS or SSL/TLS, or another sign-in method.",
            match config.settings.connection.incoming_login {
                LoginMethod::Plain => "PLAIN",
                _ => "USER and PASS",
            }
        ))),
        pop3::Error::Tls(message) => {
            Failure::Other(CoreError::Tls(format!("POP3 {host}:{port}: {message}")))
        }
        pop3::Error::CertificateName(mismatch) => Failure::Other(
            CoreError::CertificateNameMismatch(Box::new(crate::net::tls::CertificateMismatch {
                protocol: "POP3",
                host: host.to_owned(),
                port,
                certificate: mismatch.certificate,
                changed: mismatch.changed,
            })),
        ),
        pop3::Error::KeyExchange { failure, detail } => Failure::Other(CoreError::KeyExchange(
            Box::new(crate::net::tls::KeyExchangeMismatch {
                protocol: "POP3",
                host: host.to_owned(),
                port,
                failure,
                detail,
                asked: false,
            }),
        )),
        pop3::Error::Refused {
            command: "STLS", ..
        } => Failure::Other(CoreError::Tls(format!(
            "POP3 {host}:{port}: {error}. Check the server port and security mode."
        ))),
        error => Failure::Other(CoreError::Pop3(format!("{host}:{port}: {error}"))),
    }
}

fn no_unique_ids(config: &AccountConfig) -> Failure {
    Failure::Other(CoreError::Pop3(format!(
        "{} doesn't support UIDL, which downloading each message only once depends on",
        config.incoming_host
    )))
}

async fn load_password(
    ctx: &SyncCtx,
    config: &AccountConfig,
) -> std::result::Result<String, Failure> {
    credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password)
        .await
        .map_err(|error| match error {
            CoreError::Auth(message) => Failure::Credentials(message),
            CoreError::NeedsReauth => Failure::Credentials(error.to_string()),
            error => Failure::Other(error),
        })
}

async fn connect(
    config: &AccountConfig,
    password: &str,
) -> std::result::Result<pop3::Session, Failure> {
    let connection = &config.settings.connection;
    let server = pop3::Server {
        owner: config.proxy_owner(),
        host: &config.incoming_host,
        port: config.incoming_port,
        security: connection.incoming_security,
        trusted_certificate_pem: &connection.trusted_certificate_pem,
        certificate_exceptions: &connection.certificate_exceptions,
        dhe_servers: &connection.dhe_servers,
        login: connection.incoming_login,
        timeout: connection.server_timeout(),
    };
    pop3::Session::connect(&server, &config.username, password)
        .await
        .map_err(|error| failure(config, error))
}

/// What a sign-in during account setup learned about the server.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Probe {
    pub signed_in_at: i64,
    pub login_delay: Option<Duration>,
    pub expire: Option<pop3::Expire>,
}

/// Sign in and make sure the server can tell its messages apart, which
/// downloading each message once depends on.
pub(crate) async fn probe(config: &AccountConfig, password: &str) -> Result<Probe> {
    let mut session = connect(config, password)
        .await
        .map_err(Failure::into_error)?;
    let signed_in_at = now_ms();
    let capabilities = session.capabilities().clone();
    if !capabilities.announced {
        match session.unique_ids().await {
            Ok(_) => {}
            Err(pop3::Error::Refused { .. }) => return Err(no_unique_ids(config).into_error()),
            Err(error) => return Err(failure(config, error).into_error()),
        }
    } else if !capabilities.uidl {
        return Err(no_unique_ids(config).into_error());
    }
    // Nothing was retrieved, so QUIT changes nothing on the server.
    if let Err(error) = session.quit().await {
        tracing::debug!(%error, "POP3 QUIT after the setup check failed");
    }
    Ok(Probe {
        signed_in_at,
        login_delay: capabilities.login_delay,
        expire: capabilities.expire,
    })
}

/// How a sync ended.
#[derive(Debug)]
enum Synced {
    /// Every listed message is accounted for.
    Complete,
    /// The session's budget ran out with messages left to download or
    /// remove, after it held the mailbox for this long.
    Partial { held: Duration },
    /// The server accepts no sign-in before this time.
    NotBefore(i64),
}

/// What a worker found when it first reached the server: mail that came in
/// while Flectar Mail wasn't following the account. Catching up with it stays
/// silent, as IMAP's Inbox baseline and the Gmail and JMAP live cutoffs keep
/// it.
#[derive(Debug)]
struct CatchUp {
    /// When that session signed in.
    since: i64,
    /// The UIDLs the server listed then.
    listed: HashSet<String>,
}

/// What a worker keeps between sessions.
#[derive(Debug, Default)]
struct Seen {
    catch_up: Option<CatchUp>,
    dealt_with: Option<DealtWith>,
}

/// A mailbox a session left with every message accounted for.
#[derive(Debug)]
struct DealtWith {
    /// How many messages it had and their size, as STAT gives them.
    maildrop: (u32, u64),
    /// The UIDL of its last message. A server adds new mail behind it.
    last: Option<String>,
    /// When it was listed. Other messages can change without these.
    listed_at: Instant,
    /// The settings that decided what to download and remove.
    mail_history: MailHistory,
    keep_on_server: KeepOnServer,
}

impl DealtWith {
    /// Whether a mailbox that is now `maildrop` needs no listing: nothing
    /// came, went or changed in the settings, and nothing the account has to
    /// do there is due.
    async fn still(
        &self,
        ctx: &SyncCtx,
        config: &AccountConfig,
        maildrop: (u32, u64),
    ) -> Result<bool> {
        let keep = config.settings.keep_on_server;
        if self.maildrop != maildrop
            || self.listed_at.elapsed() >= LISTING_EVERY
            || self.mail_history != config.settings.mail_history
            || self.keep_on_server != keep
        {
            return Ok(false);
        }
        let account_id = config.id;
        let now = now_ms();
        ctx.db
            .read(move |conn| {
                Ok(!repo::pop3::retry_due(conn, account_id, now)?
                    && (keep == KeepOnServer::Always
                        || repo::pop3::removable(conn, account_id, keep, now)?.is_empty()))
            })
            .await
    }
}

async fn sync(
    ctx: &SyncCtx,
    config: &AccountConfig,
    seen: &mut Seen,
) -> std::result::Result<Synced, Failure> {
    let account_id = config.id;
    let (state, account_created_at) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::pop3::sync_state(conn, account_id)?,
                repo::accounts::created_at(conn, account_id)?,
            ))
        })
        .await?;
    if let Some(at) = state.next_sign_in_at()
        && at > now_ms()
    {
        return Ok(Synced::NotBefore(at));
    }
    let password = load_password(ctx, config).await?;
    let mut session = connect(config, &password).await?;
    let held_since = Instant::now();
    set_state(ctx, account_id, "syncing").await;
    let signed_in_at = now_ms();
    let capabilities = session.capabilities().clone();
    ctx.db
        .write(move |conn| {
            repo::pop3::record_sign_in(
                conn,
                account_id,
                signed_in_at,
                capabilities.login_delay,
                capabilities.expire,
            )
        })
        .await?;

    // The two numbers of a server that keeps no mail say little about what is
    // left there, so its mailbox is always listed.
    let maildrop = if capabilities.keeps_no_mail() {
        None
    } else {
        session
            .status()
            .await
            .map_err(|error| failure(config, error))?
    };
    let dealt_with = seen.dealt_with.take();
    if let (Some(maildrop), Some(before)) = (maildrop, dealt_with)
        && before.still(ctx, config, maildrop).await?
        && (maildrop.0 == 0
            || session
                .unique_id(maildrop.0)
                .await
                .map_err(|error| failure(config, error))?
                .is_some_and(|last| before.last.as_ref() == Some(&last)))
    {
        if let Err(error) = session.quit().await {
            tracing::debug!(account_id, %error, "POP3 QUIT failed");
        }
        seen.dealt_with = Some(before);
        return Ok(Synced::Complete);
    }

    let listed_at = Instant::now();
    let listing = list(&mut session, config).await?;
    let catch_up = seen.catch_up.get_or_insert_with(|| CatchUp {
        since: signed_in_at,
        listed: listing.iter().map(|message| message.uidl.clone()).collect(),
    });
    let known = ctx
        .db
        .read(move |conn| repo::pop3::known_uidls(conn, account_id))
        .await?;
    let cutoff = history_cutoff(config, &capabilities, signed_in_at);
    let mut planned = plan(
        &listing,
        &known,
        cutoff,
        capabilities.keeps_no_mail(),
        signed_in_at,
    );
    // Mail found by the first complete download is history, not news, and so
    // is mail that reached the server before the account was added.
    let first_synced = state.first_synced_at.is_some();
    for candidate in &mut planned {
        candidate.news = News {
            arrival_since: first_synced.then(|| ingest::live_since(account_created_at)),
            live_since: (!catch_up.listed.contains(&candidate.uidl))
                .then(|| ingest::live_since(catch_up.since)),
        };
    }
    let listed: HashSet<String> = listing.iter().map(|message| message.uidl.clone()).collect();
    ctx.db
        .write(move |conn| {
            let listed = listed.iter().map(String::as_str).collect();
            repo::pop3::reconcile_listing(conn, account_id, &known, &listed, signed_in_at)
        })
        .await?;

    // The mail folder notes that originals are being written until each is
    // part of the account or gone again.
    let originals = crate::mail_files::Originals::of(&ctx.paths, account_id);
    let downloaded = download(
        ctx,
        config,
        &mut session,
        planned,
        cutoff,
        signed_in_at,
        &originals,
    )
    .await;
    originals.settle().await;
    let downloaded = downloaded?;
    if downloaded == Downloaded::All {
        ctx.db
            .write(move |conn| repo::pop3::record_first_sync(conn, account_id, now_ms()))
            .await?;
    }
    let removed = match downloaded {
        Downloaded::All | Downloaded::Partly => remove(ctx, config, &mut session, &listing).await?,
        Downloaded::Ended => Removed {
            all: false,
            marked: 0,
        },
    };
    // Everything retrieved is stored, so the server may now act on the
    // session and remove what it was asked to. After a cut-short response
    // the client sends nothing more.
    match session.quit().await {
        Ok(()) => {
            ctx.db
                .write(move |conn| repo::pop3::record_quit(conn, account_id, signed_in_at))
                .await?;
        }
        Err(error) => tracing::debug!(account_id, %error, "POP3 QUIT failed"),
    }
    if downloaded != Downloaded::All || !removed.all {
        return Ok(Synced::Partial {
            held: held_since.elapsed(),
        });
    }
    // What was removed is no longer in the numbers from before.
    if removed.marked == 0 {
        seen.dealt_with = maildrop.map(|maildrop| DealtWith {
            maildrop,
            last: listing
                .iter()
                .find(|message| message.number == maildrop.0)
                .map(|message| message.uidl.clone()),
            listed_at,
            mail_history: config.settings.mail_history,
            keep_on_server: config.settings.keep_on_server,
        });
    }
    Ok(Synced::Complete)
}

/// A message in the server's listing.
struct Listed {
    number: u32,
    uidl: String,
    size: u64,
}

async fn list(
    session: &mut pop3::Session,
    config: &AccountConfig,
) -> std::result::Result<Vec<Listed>, Failure> {
    let capabilities = session.capabilities();
    if capabilities.announced && !capabilities.uidl {
        return Err(no_unique_ids(config));
    }
    let (ids, sizes) = match session.listing().await {
        Ok(listing) => listing,
        Err(pop3::Error::Refused {
            command: "UIDL", ..
        }) => return Err(no_unique_ids(config)),
        Err(error) => return Err(failure(config, error)),
    };
    let sizes: HashMap<u32, u64> = sizes.into_iter().collect();
    Ok(ids
        .into_iter()
        .map(|(number, uidl)| Listed {
            number,
            size: sizes.get(&number).copied().unwrap_or(0),
            uidl,
        })
        .collect())
}

/// A listed message to download.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    number: u32,
    uidl: String,
    size: u64,
    /// The message's date, when already known.
    sent_at: Option<i64>,
    attempts: i64,
    /// The account has it already. It is retrieved again only for a server
    /// that keeps no mail to let go of it, as the session that retrieved it
    /// ended without QUIT.
    release: bool,
    /// What it counts as once it's here. The session settles it.
    news: News,
}

/// Whether a downloaded message is news: new mail that rules sort (#238),
/// and that may notify when it came while Flectar Mail followed the account.
/// The session settles that from what the server listed, and the message
/// from when it reached the server: its topmost Received field, or else its
/// date. A server may list only its oldest messages until they are
/// retrieved, as Gmail's does, and so hand over mail from before the account
/// was added, or from while the app was closed, long after its first listing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct News {
    /// Rules sort mail that reached the server from this time on. None until
    /// the first complete download, whose mail is all history.
    arrival_since: Option<i64>,
    /// Mail that reached the server from this time on may notify. None for
    /// mail the server listed when this worker first reached it.
    live_since: Option<i64>,
}

impl News {
    /// Whether rules sort a message that reached the server at `reached`.
    fn arrival(self, reached: Option<i64>) -> bool {
        self.arrival_since
            .is_some_and(|since| reached.is_none_or(|at| at >= since))
    }

    /// Whether a message that reached the server at `reached` may notify.
    fn live(self, reached: Option<i64>) -> bool {
        self.arrival(reached)
            && self
                .live_since
                .is_some_and(|since| reached.is_none_or(|at| at >= since))
    }
}

/// How far back the session downloads: the account's mail history, unless
/// it can't apply. Mail older than the history stays on the server, which a
/// server that announces EXPIRE 0 doesn't permit (RFC 2449 section 6.7). Such
/// a server may also list only its oldest messages until they are retrieved,
/// as Gmail's lists about 250 at a time, so mail left there would keep newer
/// mail from ever arriving. Without TOP a message's date is only known once
/// it is retrieved, and a retrieved message must be kept, so the history
/// can't apply then either.
fn history_cutoff(
    config: &AccountConfig,
    capabilities: &pop3::Capabilities,
    now: i64,
) -> Option<i64> {
    let dated_ahead = capabilities.top || !capabilities.announced;
    let may_stay = !capabilities.keeps_no_mail();
    config
        .settings
        .mail_history
        .cutoff_ms_at(now)
        .filter(|_| dated_ahead && may_stay)
}

/// The listed messages to download, newest first. A server numbers its
/// messages oldest first. It must not repeat a UIDL; if one does, only the
/// newest message under it is downloaded. A server that keeps no mail lists
/// a message the account has only when the session that retrieved it ended
/// without QUIT, and it is retrieved again then: Gmail lists the oldest
/// messages it holds first, so mail left there would hold up newer mail.
fn plan(
    listing: &[Listed],
    known: &HashMap<String, KnownUidl>,
    cutoff: Option<i64>,
    keeps_no_mail: bool,
    now: i64,
) -> Vec<Candidate> {
    let mut newest_first: Vec<&Listed> = listing.iter().collect();
    newest_first.sort_by_key(|message| std::cmp::Reverse(message.number));
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for message in newest_first {
        if !seen.insert(message.uidl.as_str()) {
            tracing::warn!(
                number = message.number,
                "POP3 server listed a UIDL twice; keeping its newest message"
            );
            continue;
        }
        let (sent_at, attempts, release) = match known.get(&message.uidl) {
            None => (None, 0, false),
            Some(entry) => {
                let on_device = matches!(entry.state, UidlState::Stored | UidlState::Matched);
                let due = match entry.state {
                    UidlState::Stored | UidlState::Matched => {
                        keeps_no_mail && entry.retrieved_in.is_some()
                    }
                    // Reconsidered once the mail history reaches back to it.
                    UidlState::Skipped => {
                        cutoff.is_none_or(|cutoff| entry.sent_at.is_none_or(|at| at >= cutoff))
                    }
                    UidlState::Failed => entry.retry_at.is_some_and(|at| at <= now),
                };
                if !due {
                    continue;
                }
                (entry.sent_at, entry.attempts, on_device)
            }
        };
        candidates.push(Candidate {
            number: message.number,
            uidl: message.uidl.clone(),
            size: message.size,
            sent_at,
            attempts,
            release,
            news: News::default(),
        });
    }
    candidates
}

/// How far a session's download got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Downloaded {
    /// Every planned message was dealt with.
    All,
    /// The session's budget ran out first.
    Partly,
    /// The session can't continue.
    Ended,
}

/// Download planned messages until the session's budget runs out.
async fn download(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut pop3::Session,
    candidates: Vec<Candidate>,
    cutoff: Option<i64>,
    signed_in_at: i64,
    originals: &crate::mail_files::Originals,
) -> std::result::Result<Downloaded, Failure> {
    let deadline = Instant::now() + SESSION_BUDGET;
    let mut left = SESSION_MESSAGES;
    // Held for more than a group.
    let bulk_writes = (candidates.len() > GROUP_MESSAGES).then(|| ctx.db.bulk_writes());
    for batch in candidates.chunks(GROUP_MESSAGES) {
        if Instant::now() >= deadline || left == 0 {
            return Ok(Downloaded::Partly);
        }
        let dates = match cutoff {
            Some(_) => read_dates(session, config, batch).await?,
            None => vec![None; batch.len()],
        };
        let wanted = set_aside(ctx, config.id, batch, &dates, cutoff).await?;
        let mut group = Group {
            ctx,
            account_id: config.id,
            signed_in_at,
            originals,
            messages: Vec::new(),
            released: Vec::new(),
            bytes: 0,
            since: Instant::now(),
            in_bulk: bulk_writes.is_some(),
        };
        let fetched = fetch(config, session, &wanted, deadline, &mut left, &mut group).await;
        // What arrived before a failure is kept as well.
        group.store().await?;
        match fetched? {
            Downloaded::All => {}
            ended => return Ok(ended),
        }
    }
    Ok(Downloaded::All)
}

/// Record the messages of a batch that aren't to be retrieved, those older
/// than the mail history and those too large, and return the others.
async fn set_aside<'a>(
    ctx: &SyncCtx,
    account_id: i64,
    batch: &'a [Candidate],
    dates: &[Option<i64>],
    cutoff: Option<i64>,
) -> Result<Vec<&'a Candidate>> {
    let mut wanted = Vec::new();
    let mut skipped = Vec::new();
    for (candidate, date) in batch.iter().zip(dates) {
        if candidate.release {
            wanted.push(candidate);
        } else if let Some(cutoff) = cutoff
            && let Some(sent_at) = candidate.sent_at.or(*date)
            && sent_at < cutoff
        {
            skipped.push((candidate.uidl.clone(), candidate.size, sent_at));
        } else if candidate.size > crate::MAX_CACHED_MESSAGE_BYTES as u64 {
            record_failure(ctx, account_id, candidate, &too_large(), None).await?;
        } else {
            wanted.push(candidate);
        }
    }
    if !skipped.is_empty() {
        ctx.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for (uidl, size, sent_at) in &skipped {
                    repo::pop3::record_skipped(&tx, account_id, uidl, *size, *sent_at)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
    }
    Ok(wanted)
}

fn too_large() -> String {
    format!(
        "the message is larger than the {} MiB limit",
        crate::MAX_CACHED_MESSAGE_BYTES / (1024 * 1024)
    )
}

/// The dates of the batch's messages that don't have one yet, from their
/// header sections.
async fn read_dates(
    session: &mut pop3::Session,
    config: &AccountConfig,
    batch: &[Candidate],
) -> std::result::Result<Vec<Option<i64>>, Failure> {
    let wanted: Vec<u32> = batch
        .iter()
        .filter(|candidate| candidate.sent_at.is_none())
        .map(|candidate| candidate.number)
        .collect();
    if wanted.is_empty() {
        return Ok(vec![None; batch.len()]);
    }
    let sections = session
        .headers(&wanted, MAX_HEADER_BYTES)
        .await
        .map_err(|error| failure(config, error))?;
    let mut dates: HashMap<u32, Option<i64>> = wanted
        .into_iter()
        .zip(sections)
        .map(|(number, section)| {
            let date = section
                .and_then(|bytes| crate::mime::parse_header_block(&bytes).ok())
                .and_then(|headers| headers.date_ms);
            (number, date)
        })
        .collect();
    Ok(batch
        .iter()
        .map(|candidate| dates.remove(&candidate.number).flatten())
        .collect())
}

/// Retrieve messages into `group`, which is stored whenever it is full or
/// has waited long enough. A server that takes commands ahead has the next
/// ones asked for while it still sends. A message the server refuses, or one
/// over the size limit, is recorded and skipped. Any other failure ends the
/// session before anything retrieved could be lost.
async fn fetch(
    config: &AccountConfig,
    session: &mut pop3::Session,
    wanted: &[&Candidate],
    deadline: Instant,
    left: &mut usize,
    group: &mut Group<'_>,
) -> std::result::Result<Downloaded, Failure> {
    let ahead = session.capabilities().pipelining;
    let mut waiting = wanted.iter().copied();
    let mut next = waiting.next();
    let mut requested: VecDeque<&Candidate> = VecDeque::new();
    let mut requested_bytes = 0_u64;
    loop {
        while let Some(candidate) = next
            && requested.len() < *left
            && Instant::now() < deadline
            && (requested.is_empty()
                || (ahead && requested_bytes.saturating_add(candidate.size) <= GROUP_BYTES))
        {
            session
                .request(candidate.number)
                .await
                .map_err(|error| failure(config, error))?;
            requested_bytes += candidate.size;
            requested.push_back(candidate);
            next = waiting.next();
        }
        let Some(candidate) = requested.pop_front() else {
            return Ok(match next {
                None => Downloaded::All,
                Some(_) => Downloaded::Partly,
            });
        };
        requested_bytes -= candidate.size;
        // What is here doesn't wait for a large message, and new mail not for
        // one that takes a slow line some seconds.
        let news = candidate.news.arrival_since.is_some();
        if (news && candidate.size > LARGE_MESSAGE)
            || group.bytes.saturating_add(candidate.size) > GROUP_BYTES
            || group.since.elapsed() >= GROUP_WAIT
        {
            group.store().await?;
        }
        match session.receive(crate::MAX_CACHED_MESSAGE_BYTES).await {
            Ok(raw) => {
                group.add(candidate, raw);
                *left -= 1;
            }
            Err(error @ pop3::Error::Refused { .. }) => group.refused(candidate, &error).await?,
            Err(pop3::Error::TooLarge(_)) => {
                if !candidate.release {
                    let account_id = group.account_id;
                    record_failure(group.ctx, account_id, candidate, &too_large(), None).await?;
                }
                return Ok(Downloaded::Ended);
            }
            Err(error) => return Err(failure(config, error)),
        }
    }
}

/// Retrieved messages on their way into the account.
struct Group<'a> {
    ctx: &'a SyncCtx,
    account_id: i64,
    signed_in_at: i64,
    originals: &'a crate::mail_files::Originals,
    messages: Vec<(Candidate, Vec<u8>)>,
    /// The UIDLs of messages the account has already, retrieved again for a
    /// server that keeps no mail to let go of them when this session ends
    /// with QUIT. Gmail expects a client to download such mail again after a
    /// session that ended any other way.
    released: Vec<String>,
    /// The size of the messages.
    bytes: u64,
    /// When the first of them arrived.
    since: Instant,
    /// Many more come with them.
    in_bulk: bool,
}

impl Group<'_> {
    fn add(&mut self, candidate: &Candidate, raw: Vec<u8>) {
        if self.messages.is_empty() && self.released.is_empty() {
            self.since = Instant::now();
        }
        if candidate.release {
            self.released.push(candidate.uidl.clone());
        } else {
            self.bytes += raw.len() as u64;
            self.messages.push((candidate.clone(), raw));
        }
    }

    /// Record a message the server refused to send, to be tried again.
    async fn refused(&self, candidate: &Candidate, error: &pop3::Error) -> Result<()> {
        if candidate.release {
            // A later session tries again.
            tracing::debug!(account_id = self.account_id, %error, "the POP3 server refused mail this device has");
            return Ok(());
        }
        let delay = REFUSED_RETRY_MS
            .saturating_mul(1 << candidate.attempts.clamp(0, 10))
            .min(MAX_REFUSED_RETRY_MS);
        let retry_at = now_ms().saturating_add(delay);
        let error = error.to_string();
        record_failure(self.ctx, self.account_id, candidate, &error, Some(retry_at)).await
    }

    /// Make what is in the group part of the account, and empty it.
    async fn store(&mut self) -> std::result::Result<(), Failure> {
        let (account_id, session) = (self.account_id, self.signed_in_at);
        let released = std::mem::take(&mut self.released);
        if !released.is_empty() {
            self.ctx
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    for uidl in &released {
                        repo::pop3::record_retrieved(&tx, account_id, uidl, session)?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        self.bytes = 0;
        let messages = std::mem::take(&mut self.messages);
        if messages.is_empty() {
            return Ok(());
        }
        if self.in_bulk {
            self.ctx.db.bulk_turn().await;
        }
        store(self.ctx, account_id, messages, session, self.originals)
            .await
            .map_err(|error| {
                Failure::Other(CoreError::Other(format!(
                    "couldn't save downloaded mail: {error}"
                )))
            })
    }
}

async fn record_failure(
    ctx: &SyncCtx,
    account_id: i64,
    candidate: &Candidate,
    error: &str,
    retry_at: Option<i64>,
) -> Result<()> {
    let uidl = candidate.uidl.clone();
    let size = candidate.size;
    let error = error.to_owned();
    ctx.db
        .write(move |conn| {
            repo::pop3::record_failed(conn, account_id, &uidl, size, &error, retry_at)
        })
        .await
}

struct Removed {
    /// Everything due was marked.
    all: bool,
    marked: usize,
}

/// Mark the mail the account's setting no longer keeps on the server. The
/// server removes it at QUIT and keeps it if the session ends any other way.
async fn remove(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut pop3::Session,
    listing: &[Listed],
) -> std::result::Result<Removed, Failure> {
    let keep = config.settings.keep_on_server;
    if keep == KeepOnServer::Always {
        return Ok(Removed {
            all: true,
            marked: 0,
        });
    }
    let account_id = config.id;
    let now = now_ms();
    let due = ctx
        .db
        .read(move |conn| repo::pop3::removable(conn, account_id, keep, now))
        .await?;
    // A UIDL the server repeats doesn't tell its messages apart, and one
    // listed with another size than it was downloaded with may name another
    // message now. Neither is removed.
    let mut listed: HashMap<&str, Option<&Listed>> = HashMap::new();
    for message in listing {
        listed
            .entry(message.uidl.as_str())
            .and_modify(|entry| *entry = None)
            .or_insert(Some(message));
    }
    let deadline = Instant::now() + REMOVAL_BUDGET;
    let mut marked = 0;
    for message in due {
        let Some(Some(server)) = listed.get(message.uidl.as_str()) else {
            continue;
        };
        if server.size != message.size
            || (!message.deleted && !original_exists(message.original.as_deref()).await)
        {
            continue;
        }
        if marked == SESSION_REMOVALS || Instant::now() >= deadline {
            return Ok(Removed { all: false, marked });
        }
        match session.delete(server.number).await {
            Ok(()) => marked += 1,
            Err(error @ pop3::Error::Refused { .. }) => {
                tracing::debug!(account_id, %error, "the POP3 server kept a message it was asked to remove");
            }
            Err(error) => return Err(failure(config, error)),
        }
    }
    Ok(Removed { all: true, marked })
}

/// Whether a message's original is on this device, so that the server's
/// copy isn't the only one.
async fn original_exists(path: Option<&str>) -> bool {
    match path {
        Some(path) => tokio::fs::metadata(path)
            .await
            .is_ok_and(|metadata| metadata.is_file()),
        None => false,
    }
}

/// How the file names of downloaded POP3 originals end.
pub(crate) const ORIGINAL_SUFFIX: &str = ".pop3.eml";

/// A file name for a message's original. Names don't derive from the UIDL,
/// which servers may reuse once a message is gone.
fn new_original_name() -> String {
    format!("{:032x}{ORIGINAL_SUFFIX}", rand::random::<u128>())
}

/// A retrieved message whose original is on stable storage.
struct Ready {
    candidate: Candidate,
    parsed: ParsedBody,
    path: PathBuf,
    /// Rules sort it.
    arrival: bool,
    /// Rules on any header read them from the original (#238).
    header_fields: Option<Vec<(String, String)>>,
    /// It may notify.
    live: bool,
}

/// Keep retrieved messages, in order: their originals on stable storage
/// first, then one durable transaction that makes them part of the account.
/// If one can't be, those before it still are.
async fn store(
    ctx: &SyncCtx,
    account_id: i64,
    messages: Vec<(Candidate, Vec<u8>)>,
    signed_in_at: i64,
    originals: &crate::mail_files::Originals,
) -> Result<()> {
    let mut failed = None;
    let mut read = Vec::with_capacity(messages.len());
    for (candidate, raw) in messages {
        match crate::tasks::spawn_blocking(move || (ingest::parse_or_text(&raw), raw)).await {
            Ok((parsed, raw)) => read.push((candidate, parsed, raw)),
            Err(error) => {
                failed = Some(CoreError::Other(error.to_string()));
                break;
            }
        }
    }
    let news = |candidate: &Candidate, parsed: &ParsedBody| {
        let reached = parsed.headers.received_ms.or(parsed.headers.date_ms);
        (
            candidate.news.arrival(reached),
            candidate.news.live(reached),
        )
    };
    let names = if read
        .iter()
        .any(|(message, parsed, _)| news(message, parsed).0)
    {
        ctx.db
            .read(move |conn| crate::rules::header_names(conn, account_id))
            .await?
    } else {
        Default::default()
    };
    let mut files = Vec::with_capacity(read.len());
    let mut ready = Vec::with_capacity(read.len());
    for (candidate, parsed, raw) in read {
        let (arrival, live) = news(&candidate, &parsed);
        ready.push(Ready {
            arrival,
            live,
            header_fields: arrival.then(|| crate::mime::header_fields(&raw, &names)),
            candidate,
            parsed,
            path: PathBuf::new(),
        });
        files.push((new_original_name(), raw));
    }
    let paths = originals.write_all(files, "POP3 message").await?;
    for (message, path) in ready.iter_mut().zip(paths) {
        message.path = path;
    }

    let ready = Arc::new(ready);
    let all = 0..ready.len();
    let mut committed = 0;
    match commit(
        ctx,
        account_id,
        &ready,
        all.clone(),
        signed_in_at,
        originals,
    )
    .await
    {
        Ok(()) => committed = ready.len(),
        // One message the store refuses would hold up the others for good.
        Err(error) if ready.len() > 1 => {
            tracing::warn!(account_id, %error, "storing POP3 mail one by one after a group failed");
            for index in all {
                let one = index..index + 1;
                if let Err(error) =
                    commit(ctx, account_id, &ready, one, signed_in_at, originals).await
                {
                    failed = Some(error);
                    break;
                }
                committed += 1;
            }
        }
        Err(error) => failed = Some(error),
    }
    for message in &ready[committed..] {
        originals.discard(&message.path).await;
    }
    failed.map_or(Ok(()), Err)
}

/// What a transaction made of the messages it stored.
struct Committed {
    /// Those that are new to the account, with their place in the group.
    inserted: Vec<(usize, i64)>,
    /// Those the account had already, whose originals go.
    had: Vec<usize>,
    thread_ids: Vec<i64>,
    /// The threads that queued a notification.
    fresh: Vec<i64>,
}

/// Make the messages of `range` part of the account in one durable
/// transaction. After an error none of them is, and their originals are left
/// to the caller.
async fn commit(
    ctx: &SyncCtx,
    account_id: i64,
    ready: &Arc<Vec<Ready>>,
    range: std::ops::Range<usize>,
    signed_in_at: i64,
    originals: &crate::mail_files::Originals,
) -> Result<()> {
    if range.is_empty() {
        return Ok(());
    }
    let messages = ready.clone();
    let Committed {
        inserted,
        had,
        thread_ids,
        fresh,
    } = ctx
        .db
        .write_durable(move |tx| {
            let now = now_ms();
            let inbox = repo::folders::by_role(tx, account_id, roles::INBOX)?
                .ok_or_else(|| CoreError::NotFound("POP3 Inbox".into()))?;
            let mut importer = Importer::new(tx, account_id)?;
            let sorter = if messages[range.clone()]
                .iter()
                .any(|message| message.arrival)
            {
                Some(crate::rules::Sorter::load(tx, account_id)?)
            } else {
                None
            };
            let mut inserted = Vec::new();
            let mut had = Vec::new();
            let mut receipt_threads = Vec::new();
            for (index, message) in range.clone().zip(&messages[range]) {
                let Ready {
                    candidate, parsed, ..
                } = message;
                let sent_at = parsed.headers.date_ms;
                // A message the account already has stays where it is, such as
                // the Sent copy of mail the user sent to themselves.
                if let Some(message_id) = parsed.headers.message_id.as_deref()
                    && let Some(existing) =
                        repo::messages::of_server_message(tx, account_id, message_id, false, None)?
                {
                    repo::sent_drafts::note_arrived(tx, existing.id)?;
                    repo::pop3::record_matched(
                        tx,
                        account_id,
                        &candidate.uidl,
                        candidate.size,
                        sent_at,
                        existing.id,
                        now,
                    )?;
                    repo::pop3::record_retrieved(tx, account_id, &candidate.uidl, signed_in_at)?;
                    had.push(index);
                    continue;
                }
                let imported = importer.insert(
                    tx,
                    &parsed.headers,
                    &Delivery {
                        folder_id: inbox.id,
                        folder_role: Some(roles::INBOX),
                        uid: None,
                        received_ms: None,
                        seen: false,
                        flagged: false,
                        draft: false,
                        has_attachments: parsed
                            .attachments
                            .iter()
                            .any(crate::mime::ParsedAttachment::is_file),
                        size: i64::try_from(candidate.size).ok(),
                        // POP3 keeps no flags; this device records the answer.
                        receipt_handled: false,
                    },
                )?;
                receipt_threads.extend(ingest::store_body_unindexed(
                    tx,
                    imported.message_id,
                    &message.path.to_string_lossy(),
                    parsed,
                )?);
                repo::threads::recompute(tx, imported.thread_id)?;
                // Mail from a blocked sender goes to Spam as it arrives. Then
                // rules sort new mail, and what they file away or mark read
                // stays silent.
                if !crate::turn_away(tx, imported.message_id)? {
                    let sorted = match &sorter {
                        // The whole message is here: nothing waits.
                        Some(sorter) if message.arrival => sorter.arrived(
                            tx,
                            imported.message_id,
                            crate::rules::Arrival {
                                headers: message.header_fields.clone(),
                                text: parsed.text.clone(),
                                attachments_known: true,
                                keywords: Vec::new(),
                            },
                        )?,
                        _ => {
                            crate::ignored_mail::found(tx, imported.message_id)?;
                            Default::default()
                        }
                    };
                    if !sorted.unwanted {
                        importer.learn_contacts(tx, &parsed.headers, &imported)?;
                    }
                    importer.announce(tx, &imported, message.live && !sorted.silent())?;
                }
                repo::pop3::record_stored(
                    tx,
                    account_id,
                    &candidate.uidl,
                    candidate.size,
                    sent_at,
                    imported.message_id,
                    now,
                )?;
                repo::pop3::record_retrieved(tx, account_id, &candidate.uidl, signed_in_at)?;
                inserted.push((index, imported.message_id));
            }
            let (mut thread_ids, fresh) = importer.finish(tx)?;
            for thread_id in receipt_threads {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            let stored = inserted.iter().map(|(_, message_id)| *message_id).collect();
            repo::search::index_messages(tx, stored)?;
            Ok(Committed {
                inserted,
                had,
                thread_ids,
                fresh,
            })
        })
        .await?;
    for index in had {
        originals.discard(&ready[index].path).await;
    }
    if inserted.is_empty() {
        return Ok(());
    }
    for (index, message_id) in inserted {
        let calendars = ingest::calendar_parts(&ready[index].parsed);
        if let Err(error) = ingest::store_calendar_events(
            ctx,
            account_id,
            vec![(message_id, calendars)],
            ingest::Arrival::Received,
        )
        .await
        {
            tracing::warn!(account_id, message_id, %error, "could not record a POP3 message's invitations");
        }
    }
    ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    // A copy of what may have gone out proves that it did.
    crate::queue::arrived::end_sends(ctx, account_id).await;
    if !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh,
        });
    }
    Ok(())
}

/// Store the body of a message that was stored without one, from its
/// original, which is downloaded again if it isn't on this device either.
async fn read_body(ctx: &SyncCtx, config: &AccountConfig, message_id: i64) -> Result<()> {
    if !super::stored_body::has_original(ctx, message_id).await? {
        restore(ctx, config, message_id).await?;
    }
    super::stored_body::store(ctx, message_id).await
}

/// Download a stored message's original again after its file went missing
/// from this device. Returns the new file's path.
async fn restore(ctx: &SyncCtx, config: &AccountConfig, message_id: i64) -> Result<String> {
    let account_id = config.id;
    let uidl = ctx
        .db
        .read(move |conn| repo::pop3::uidl_of_message(conn, message_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(MISSING_ORIGINAL.into()))?;
    let state = ctx
        .db
        .read(move |conn| repo::pop3::sync_state(conn, account_id))
        .await?;
    if let Some(at) = state.next_sign_in_at()
        && at > now_ms()
    {
        return Err(CoreError::Pop3(wait_message(at)));
    }
    let password = load_password(ctx, config)
        .await
        .map_err(Failure::into_error)?;
    let mut session = connect(config, &password)
        .await
        .map_err(Failure::into_error)?;
    let signed_in_at = now_ms();
    let capabilities = session.capabilities().clone();
    ctx.db
        .write(move |conn| {
            repo::pop3::record_sign_in(
                conn,
                account_id,
                signed_in_at,
                capabilities.login_delay,
                capabilities.expire,
            )
        })
        .await?;
    let number = session
        .unique_ids()
        .await
        .map_err(|error| failure(config, error).into_error())?
        .into_iter()
        .find_map(|(number, id)| (id == uidl).then_some(number))
        .ok_or_else(|| CoreError::NotFound(MISSING_ORIGINAL.into()))?;
    let raw = session
        .retrieve(number, crate::MAX_CACHED_MESSAGE_BYTES)
        .await
        .map_err(|error| failure(config, error).into_error())?;
    let originals = crate::mail_files::Originals::of(&ctx.paths, account_id);
    let path = match originals
        .write(&new_original_name(), &raw, "POP3 message")
        .await
    {
        Ok(path) => path,
        Err(error) => {
            originals.settle().await;
            return Err(error);
        }
    };
    let path_string = path.to_string_lossy().into_owned();
    let new_path = path_string.clone();
    let replaced = ctx
        .db
        .write_durable(move |tx| {
            let previous = repo::messages::get_row(tx, message_id)?
                .ok_or_else(|| CoreError::NotFound("message".into()))?
                .raw_path;
            tx.execute(
                "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                rusqlite::params![message_id, new_path],
            )?;
            Ok(previous)
        })
        .await;
    let replaced = match replaced {
        // Nothing refers to the original this one replaces any more.
        Ok(Some(previous)) if previous != path_string => {
            originals.discard(std::path::Path::new(&previous)).await;
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(error) => {
            originals.discard(&path).await;
            Err(error)
        }
    };
    originals.settle().await;
    replaced?;
    if let Err(error) = session.quit().await {
        tracing::debug!(account_id, %error, "POP3 QUIT after restoring a message failed");
    }
    Ok(path_string)
}

#[cfg(test)]
#[path = "pop3_tests.rs"]
mod tests;
