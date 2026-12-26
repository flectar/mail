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
use crate::models::{
    AccountConfig, AccountSettings, ConnectionSecurity, KeepOnServer, LoginMethod, now_ms, roles,
};
use crate::pop3::{self, SignInRefusal};
use crate::waiting::large_step;
use std::collections::{HashMap, HashSet};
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
/// How soon the next session continues work that reached a budget.
const CONTINUE_AFTER: Duration = Duration::from_secs(15);
/// Header sections read at once to date messages against the mail history.
const DATE_BATCH: usize = 32;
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
    let mut catch_up = None;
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
            next_sync = match large_step(sync(&ctx, &config, &mut catch_up)).await {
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
                        Synced::Partial => {
                            finish(&mut waiters, Ok(()));
                            Some(Instant::now() + CONTINUE_AFTER)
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
    /// remove.
    Partial,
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

async fn sync(
    ctx: &SyncCtx,
    config: &AccountConfig,
    catch_up: &mut Option<CatchUp>,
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

    let listing = list(&mut session, config).await?;
    let catch_up = catch_up.get_or_insert_with(|| CatchUp {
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
        Downloaded::Ended => false,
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
    Ok(if downloaded == Downloaded::All && removed {
        Synced::Complete
    } else {
        Synced::Partial
    })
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
    let ids = match session.unique_ids().await {
        Ok(ids) => ids,
        Err(pop3::Error::Refused { .. }) => return Err(no_unique_ids(config)),
        Err(error) => return Err(failure(config, error)),
    };
    let sizes: HashMap<u32, u64> = session
        .sizes()
        .await
        .map_err(|error| failure(config, error))?
        .into_iter()
        .collect();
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
    let account_id = config.id;
    let deadline = Instant::now() + SESSION_BUDGET;
    let mut downloaded = 0;
    for batch in candidates.chunks(DATE_BATCH) {
        let dates = match cutoff {
            Some(_) if Instant::now() < deadline => read_dates(session, config, batch).await?,
            _ => vec![None; batch.len()],
        };
        for (candidate, date) in batch.iter().zip(dates) {
            if Instant::now() >= deadline || downloaded >= SESSION_MESSAGES {
                return Ok(Downloaded::Partly);
            }
            if !candidate.release
                && let Some(cutoff) = cutoff
                && let Some(sent_at) = candidate.sent_at.or(date)
                && sent_at < cutoff
            {
                let uidl = candidate.uidl.clone();
                let size = candidate.size;
                ctx.db
                    .write(move |conn| {
                        repo::pop3::record_skipped(conn, account_id, &uidl, size, sent_at)
                    })
                    .await?;
                continue;
            }
            let retrieved = if candidate.release {
                release(ctx, config, session, candidate, signed_in_at).await?
            } else {
                retrieve(ctx, config, session, candidate, signed_in_at, originals).await?
            };
            match retrieved {
                Retrieved::Stored | Retrieved::Released => downloaded += 1,
                Retrieved::Deferred => {}
                Retrieved::SessionEnded => return Ok(Downloaded::Ended),
            }
        }
    }
    Ok(Downloaded::All)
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

enum Retrieved {
    Stored,
    /// Retrieved again for the server to let go of it.
    Released,
    /// Recorded as failed, to be tried again later or never.
    Deferred,
    /// The session can't continue; it ends without QUIT.
    SessionEnded,
}

/// Retrieve one message and store it. A message the server refuses, or one
/// over the size limit, is recorded and skipped. Any other failure ends the
/// session before anything retrieved could be lost.
async fn retrieve(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut pop3::Session,
    candidate: &Candidate,
    signed_in_at: i64,
    originals: &crate::mail_files::Originals,
) -> std::result::Result<Retrieved, Failure> {
    let limit = crate::MAX_CACHED_MESSAGE_BYTES;
    let too_large = format!(
        "the message is larger than the {} MiB limit",
        limit / (1024 * 1024)
    );
    if candidate.size > limit as u64 {
        record_failure(ctx, config.id, candidate, &too_large, None).await?;
        return Ok(Retrieved::Deferred);
    }
    let raw = match session.retrieve(candidate.number, limit).await {
        Ok(raw) => raw,
        Err(error @ pop3::Error::Refused { .. }) => {
            let delay = REFUSED_RETRY_MS
                .saturating_mul(1 << candidate.attempts.clamp(0, 10))
                .min(MAX_REFUSED_RETRY_MS);
            let retry_at = now_ms().saturating_add(delay);
            record_failure(
                ctx,
                config.id,
                candidate,
                &error.to_string(),
                Some(retry_at),
            )
            .await?;
            return Ok(Retrieved::Deferred);
        }
        Err(pop3::Error::TooLarge(_)) => {
            record_failure(ctx, config.id, candidate, &too_large, None).await?;
            return Ok(Retrieved::SessionEnded);
        }
        Err(error) => return Err(failure(config, error)),
    };
    store(ctx, config.id, candidate, raw, signed_in_at, originals)
        .await
        .map_err(|error| {
            Failure::Other(CoreError::Other(format!(
                "couldn't save downloaded mail: {error}"
            )))
        })?;
    Ok(Retrieved::Stored)
}

/// Retrieve a message the account has already, for a server that keeps no
/// mail to let go of it when this session ends with QUIT. Gmail expects a
/// client to download such mail again after a session that ended any other
/// way.
async fn release(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut pop3::Session,
    candidate: &Candidate,
    signed_in_at: i64,
) -> std::result::Result<Retrieved, Failure> {
    let account_id = config.id;
    match session
        .retrieve(candidate.number, crate::MAX_CACHED_MESSAGE_BYTES)
        .await
    {
        Ok(_) => {}
        // A later session tries again.
        Err(error @ pop3::Error::Refused { .. }) => {
            tracing::debug!(account_id, %error, "the POP3 server refused mail this device has");
            return Ok(Retrieved::Deferred);
        }
        Err(pop3::Error::TooLarge(_)) => return Ok(Retrieved::SessionEnded),
        Err(error) => return Err(failure(config, error)),
    }
    let uidl = candidate.uidl.clone();
    ctx.db
        .write(move |conn| repo::pop3::record_retrieved(conn, account_id, &uidl, signed_in_at))
        .await?;
    Ok(Retrieved::Released)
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

/// Mark the mail the account's setting no longer keeps on the server. The
/// server removes it at QUIT and keeps it if the session ends any other way.
/// Returns whether everything due was marked.
async fn remove(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut pop3::Session,
    listing: &[Listed],
) -> std::result::Result<bool, Failure> {
    let keep = config.settings.keep_on_server;
    if keep == KeepOnServer::Always {
        return Ok(true);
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
            return Ok(false);
        }
        match session.delete(server.number).await {
            Ok(()) => marked += 1,
            Err(error @ pop3::Error::Refused { .. }) => {
                tracing::debug!(account_id, %error, "the POP3 server kept a message it was asked to remove");
            }
            Err(error) => return Err(failure(config, error)),
        }
    }
    Ok(true)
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

/// Keep a retrieved message: its original on stable storage first, then one
/// durable transaction that makes it part of the account.
async fn store(
    ctx: &SyncCtx,
    account_id: i64,
    candidate: &Candidate,
    raw: Vec<u8>,
    signed_in_at: i64,
    originals: &crate::mail_files::Originals,
) -> Result<()> {
    let (parsed, raw) = crate::tasks::spawn_blocking(move || (ingest::parse_or_text(&raw), raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?;
    let path = originals
        .write(&new_original_name(), &raw, "POP3 message")
        .await?;
    let reached = parsed.headers.received_ms.or(parsed.headers.date_ms);
    let arrival = candidate.news.arrival(reached);
    let live = candidate.news.live(reached);
    // Rules on any header read them from the original (#238).
    let header_fields = if arrival {
        let names = ctx
            .db
            .read(move |conn| crate::rules::header_names(conn, account_id))
            .await?;
        Some(crate::mime::header_fields(&raw, &names))
    } else {
        None
    };
    drop(raw);
    let calendar_events = ingest::calendar_parts(&parsed);
    let path_string = path.to_string_lossy().into_owned();
    let uidl = candidate.uidl.clone();
    let size = candidate.size;
    let committed = ctx
        .db
        .write_durable(move |tx| {
            let now = now_ms();
            let sent_at = parsed.headers.date_ms;
            // A message the account already has stays where it is, such as
            // the Sent copy of mail the user sent to themselves.
            if let Some(message_id) = parsed.headers.message_id.as_deref()
                && let Some(existing) =
                    repo::messages::of_server_message(tx, account_id, message_id, false, None)?
            {
                repo::sent_drafts::note_arrived(tx, existing.id)?;
                repo::pop3::record_matched(tx, account_id, &uidl, size, sent_at, existing.id, now)?;
                repo::pop3::record_retrieved(tx, account_id, &uidl, signed_in_at)?;
                return Ok(None);
            }
            let inbox = repo::folders::by_role(tx, account_id, roles::INBOX)?
                .ok_or_else(|| CoreError::NotFound("POP3 Inbox".into()))?;
            let mut importer = Importer::new(tx, account_id)?;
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
                    size: i64::try_from(size).ok(),
                    // POP3 keeps no flags; this device records the answer.
                    receipt_handled: false,
                },
            )?;
            let receipt_threads =
                ingest::store_body(tx, imported.message_id, &path_string, &parsed)?;
            repo::threads::recompute(tx, imported.thread_id)?;
            // Mail from a blocked sender goes to Spam as it arrives. Then
            // rules sort new mail, and what they file away or mark read
            // stays silent.
            if !crate::turn_away(tx, imported.message_id)? {
                let sorted = if arrival {
                    // The whole message is here: nothing waits.
                    crate::rules::Sorter::load(tx, account_id)?.arrived(
                        tx,
                        imported.message_id,
                        crate::rules::Arrival {
                            headers: header_fields,
                            text: parsed.text.clone(),
                            attachments_known: true,
                            keywords: Vec::new(),
                        },
                    )?
                } else {
                    crate::ignored_mail::found(tx, imported.message_id)?;
                    Default::default()
                };
                if !sorted.unwanted {
                    importer.learn_contacts(tx, &parsed.headers, &imported)?;
                }
                importer.announce(tx, &imported, live && !sorted.silent())?;
            }
            let message_id = imported.message_id;
            let (mut thread_ids, fresh) = importer.finish(tx)?;
            for thread_id in receipt_threads {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            repo::pop3::record_stored(tx, account_id, &uidl, size, sent_at, message_id, now)?;
            repo::pop3::record_retrieved(tx, account_id, &uidl, signed_in_at)?;
            Ok(Some((message_id, thread_ids, fresh)))
        })
        .await;
    let (message_id, thread_ids, fresh) = match committed {
        Ok(Some(inserted)) => inserted,
        Ok(None) => {
            originals.discard(&path).await;
            return Ok(());
        }
        Err(error) => {
            originals.discard(&path).await;
            return Err(error);
        }
    };
    if let Err(error) = ingest::store_calendar_events(
        ctx,
        account_id,
        vec![(message_id, calendar_events)],
        ingest::Arrival::Received,
    )
    .await
    {
        tracing::warn!(account_id, message_id, %error, "could not record a POP3 message's invitations");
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
