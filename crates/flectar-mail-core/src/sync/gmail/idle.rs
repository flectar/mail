//! New Gmail mail in seconds: IMAP IDLE as a signal for the Gmail sync (#677).
//!
//! The Gmail sync reads mail only through the Gmail API, which tells of
//! nothing new until it is asked. While the account's push setting is on,
//! this keeps one IMAP connection to Gmail, signed in with the account's
//! access token (XOAUTH2: the `https://mail.google.com/` scope covers IMAP),
//! with the Inbox open read-only (EXAMINE) and waiting in IDLE. When Gmail
//! tells of a change to the Inbox, the account's sync runs the pass that its
//! timer runs, at once, as the IMAP sync does after an IDLE push. A short
//! wait joins the pushes of a burst into one pass. The Gmail API stays the
//! only source of the mail.
//!
//! The connection never reads or changes mail, and never changes the state
//! of the account. When it can't be made (IMAP is off for the account, or a
//! network blocks the port), the account checks at its interval as before,
//! and the failure is only logged. While the account needs a new sign-in,
//! the connection stays closed. So it does while the app isn't in front: a
//! phone wakes the app in the background for one check, not to wait for
//! mail. The check at the interval stays in every case: it finds mail that
//! filters move past the Inbox.

use crate::accounts::providers;
use crate::connectivity::Returned;
use crate::error::{CoreError, Result};
use crate::imap::{self, IdleOutcome, ImapCredentials, Session};
use crate::models::{AccountConfig, AccountSettings, Provider};
use crate::sync::engine::SyncCtx;
use crate::sync::pacing;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// The IMAP server that receives the account's Google token.
#[derive(Debug, Clone, Copy)]
pub(super) struct Endpoint {
    host: &'static str,
    port: u16,
    /// The certificates that this server can show in addition to the ones
    /// that the system trusts.
    trusted_certificate_pem: &'static str,
}

/// Gmail's own IMAP server, which only the system's trust store checks. The
/// signal never uses the servers or imported certificates that the account
/// stores: a backup or a synced record could set them, and then a different
/// server would receive the token.
pub(super) const GMAIL: Endpoint = Endpoint {
    host: providers::GMAIL.incoming_host,
    port: providers::GMAIL.incoming_port,
    trusted_certificate_pem: "",
};

/// How long the signal waits, before and between connections.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Pushes that come this soon after the first one join it in one sync.
    debounce: Duration,
    /// IDLE starts again this often, under the 29 minutes after which a
    /// server may end it (RFC 2177).
    renew: Duration,
    /// A connection that stayed up this long worked: if it drops, it is made
    /// again after `reconnect`, not after a wait for a failure.
    steady: Duration,
    reconnect: Duration,
    /// The wait after a failed connection, doubled after each failure that
    /// follows, up to `failed_most`.
    failed_first: Duration,
    failed_most: Duration,
    /// The same, after Gmail refused the sign-in: IMAP is off for the
    /// account, or the token is no longer good. The same sign-in tried again
    /// soon would only be refused again.
    refused_first: Duration,
    refused_most: Duration,
}

const TIMING: Timing = Timing {
    debounce: Duration::from_secs(2),
    renew: Duration::from_secs(25 * 60),
    steady: Duration::from_secs(60),
    reconnect: Duration::from_secs(2),
    failed_first: Duration::from_secs(30),
    failed_most: pacing::FAILURE_MOST,
    refused_first: pacing::REFUSED_FIRST,
    refused_most: pacing::REFUSED_MOST,
};

/// Why a connection ended.
#[derive(Debug)]
enum End {
    /// The account's sync stopped.
    Stopped,
    /// The push setting went off, the account needs a new sign-in, or the
    /// app left the front.
    Off,
    /// The connection could not be made.
    Failed(CoreError),
    /// The connection worked, then broke.
    Dropped(CoreError),
}

/// What stops a wait in IDLE before Gmail pushes a change.
#[derive(Debug)]
enum Interrupt {
    /// A push waits to be told, or IDLE is due to start again.
    Due,
    /// The account's settings changed, whether it is signed in, or whether
    /// the app is in front.
    Changed,
    /// The network came back: the connection may be dead.
    Returned,
    /// The account's sync stopped.
    Stop,
}

/// The account's sync, as the signal sees it.
struct Actor {
    /// Starts the sync's next pass now. A full queue already has it start.
    wake: mpsc::Sender<()>,
    /// True once a pass reached Gmail, so the token works; false while the
    /// account needs a new sign-in. The sync drops the sender when it ends.
    signed_in: watch::Receiver<bool>,
    /// Whether the app is in front of the user ([`crate::foreground`]).
    in_front: watch::Receiver<bool>,
    /// Mail can have come in while no connection waited for it: the
    /// connection broke, or the app left the front. The next wait in IDLE
    /// starts with a pass.
    catch_up: bool,
    /// Tells that the network came back, and whether it did since that was
    /// last looked at.
    returned: Returned,
    back: bool,
}

impl Actor {
    /// Tell the sync to run now.
    fn tell(&self, account_id: i64) {
        tracing::debug!(account_id, "Gmail IDLE: the Inbox changed, syncing now");
        let _ = self.wake.try_send(());
    }
}

/// Whether the account wants the signal: the push setting is on, and the
/// account is signed in. Marks both as seen.
fn wanted(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    let push = pacing::push(&settings.borrow_and_update());
    let signed_in = *actor.signed_in.borrow_and_update();
    push && signed_in
}

/// Whether the signal may wait in IDLE now: the account wants it, and the
/// app is in front. Marks all it reads as seen. A change of the front that
/// nothing saw yet tells of an absence, also when the app is back already.
fn on(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    let (in_front, moved) = {
        let seen = actor.in_front.borrow_and_update();
        (*seen, seen.has_changed())
    };
    if moved || !in_front {
        actor.catch_up = true;
    }
    wanted(settings, actor) && in_front
}

/// Once the settings, whether the account is signed in, or whether the app
/// is in front changed, or the network came back. False when the sync
/// stopped.
async fn changed(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    tokio::select! {
        changed = settings.changed() => changed.is_ok(),
        changed = actor.signed_in.changed() => changed.is_ok(),
        changed = actor.in_front.changed() => {
            actor.catch_up = true;
            changed.is_ok()
        }
        () = actor.returned.wait() => {
            actor.back = true;
            true
        }
    }
}

/// Wakes the account's sync, through `wake`, whenever Gmail pushes a change
/// to the Inbox. Connects only while `signed_in` is true: once a pass of the
/// sync reached Gmail, so it signs in only with a token that works and after
/// the accounts that start together took their turns, and never while the
/// account needs a new sign-in or the app isn't in front. Ends when the sync ends, which drops the
/// sender of `signed_in`.
pub(super) async fn run(
    ctx: SyncCtx,
    config: AccountConfig,
    settings: watch::Receiver<AccountSettings>,
    signed_in: watch::Receiver<bool>,
    wake: mpsc::Sender<()>,
) {
    let actor = Actor {
        wake,
        signed_in,
        in_front: crate::foreground::watch(),
        catch_up: false,
        returned: ctx.pace.returned(config.id),
        back: false,
    };
    run_with(ctx, config, settings, actor, GMAIL, TIMING).await
}

async fn run_with(
    ctx: SyncCtx,
    config: AccountConfig,
    mut settings: watch::Receiver<AccountSettings>,
    mut actor: Actor,
    server: Endpoint,
    timing: Timing,
) {
    let account_id = config.id;
    let mut asks = ctx.pace.asked(account_id);
    let mut failures = 0u32;
    let mut refusals = 0u32;
    // Gmail's own requests to wait.
    let mut limits = pacing::Backoff::default();
    loop {
        if !wait_until_on(&mut settings, &mut actor).await {
            return;
        }
        let started = Instant::now();
        // A return or a check someone asks for during the attempt brings the
        // next one.
        actor.returned.take();
        asks.take();
        actor.back = false;
        let end = match open(&ctx, &config, server).await {
            Ok(session) => {
                tracing::debug!(account_id, "Gmail IDLE: waiting for new mail");
                let end = listen(session, &mut settings, &mut actor, timing, account_id).await;
                // What was asked for while it lived needed no new one.
                asks.take();
                if started.elapsed() >= timing.steady {
                    limits.reset();
                }
                end
            }
            Err(error) => End::Failed(error),
        };
        // Gmail asked to wait, as with too many connections open. The wait is
        // an IMAP account's, but the signal's alone: the sync asks Gmail's
        // API, which has limits of its own.
        if let End::Failed(error @ CoreError::RateLimited { .. }) = &end {
            tracing::debug!(account_id, %error, "Gmail IDLE: Gmail asked to wait");
            let wait = limits.after(error).duration;
            if !pause(wait, true, &mut settings, &mut actor, &mut asks).await {
                return;
            }
            continue;
        }
        let turned_down = matches!(&end, End::Failed(error) if refused(error));
        let wait = match end {
            End::Stopped => return,
            End::Off => {
                failures = 0;
                refusals = 0;
                limits.reset();
                continue;
            }
            End::Dropped(error) => {
                tracing::debug!(account_id, %error, "Gmail IDLE: the connection dropped");
                actor.catch_up = true;
                if started.elapsed() >= timing.steady {
                    failures = 0;
                    refusals = 0;
                    timing.reconnect
                } else {
                    retry_wait(timing.failed_first, timing.failed_most, &mut failures)
                }
            }
            // Only logged: the account checks at its interval meanwhile, and
            // its sync tells of trouble with Gmail itself.
            End::Failed(error) if refused(&error) => {
                tracing::debug!(account_id, %error, "Gmail IDLE: Gmail refused the sign-in");
                retry_wait(timing.refused_first, timing.refused_most, &mut refusals)
            }
            End::Failed(error) => {
                tracing::debug!(account_id, %error, "Gmail IDLE: could not connect");
                retry_wait(timing.failed_first, timing.failed_most, &mut failures)
            }
        };
        // Accounts that failed together don't try again together.
        let wait = pacing::spread(wait, rand::random());
        if !pause(wait, turned_down, &mut settings, &mut actor, &mut asks).await {
            return;
        }
    }
}

/// Whether Gmail refused the account's sign-in.
fn refused(error: &CoreError) -> bool {
    matches!(error, CoreError::NeedsReauth | CoreError::Auth(_))
}

/// The wait after `failures` failures in a row, `first` doubled after each,
/// up to `most`. Counts this failure.
fn retry_wait(first: Duration, most: Duration, failures: &mut u32) -> Duration {
    let wait = pacing::doubled(first, most, *failures);
    *failures = failures.saturating_add(1);
    wait
}

/// Wait until the push setting is on, the account is signed in and the app
/// is in front. False when the sync stopped.
async fn wait_until_on(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    while !on(settings, actor) {
        if !changed(settings, actor).await {
            return false;
        }
    }
    true
}

/// Wait `wait`, or less when the push setting goes off or the account needs
/// a new sign-in. The app leaving the front doesn't cut the wait short:
/// each return to it would try a refused sign-in again. The network's return
/// does, and a check someone asked for, unless Gmail `turned_down` the
/// sign-in or asked to wait. The time the device slept counts as waited. The
/// checks at the interval don't cut it short: a network that blocks the port
/// would be tried at each. False when the sync stopped.
async fn pause(
    wait: Duration,
    turned_down: bool,
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    asks: &mut Returned,
) -> bool {
    let failed = Instant::now();
    let slept = crate::net::slept();
    let mut until = failed + wait;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return true,
            () = asks.wait(), if !turned_down => {
                until = until.min(failed + pacing::SOONEST);
            }
            more = changed(settings, actor) => {
                if !more {
                    return false;
                }
                let back = std::mem::take(&mut actor.back) && !turned_down;
                let missed = crate::net::slept().saturating_sub(slept);
                let over = Instant::now() + missed >= until;
                if back || over || !wanted(settings, actor) {
                    return true;
                }
            }
        }
    }
}

/// Sign in to `server` with the account's access token, and open the Inbox
/// read-only.
async fn open(ctx: &SyncCtx, config: &AccountConfig, server: Endpoint) -> Result<Session> {
    let mut session = sign_in(ctx, config, server).await?;
    let ready = async {
        if !imap::capabilities(&mut session).await?.idle {
            return Err(CoreError::Imap("the server does not offer IDLE".into()));
        }
        imap::examine(&mut session, "INBOX").await
    }
    .await;
    match ready {
        Ok(()) => Ok(session),
        Err(error) => {
            imap::logout(session).await;
            Err(error)
        }
    }
}

/// A connection to `server`, signed in with the account's access token.
pub(super) async fn sign_in(
    ctx: &SyncCtx,
    config: &AccountConfig,
    server: Endpoint,
) -> Result<Session> {
    let access_token = ctx.tokens.access_token(config.id, Provider::Gmail).await?;
    let user = if config.username.is_empty() {
        &config.email
    } else {
        &config.username
    };
    // Gmail's IMAP port speaks TLS from the first byte, and a token is never
    // sent without it. Of the account's own connection settings, only its
    // server timeout applies; its proxy applies through its owner.
    let mut connection = providers::GMAIL.connection();
    connection.trusted_certificate_pem = server.trusted_certificate_pem.to_owned();
    connection.server_timeout_secs = config.settings.connection.server_timeout_secs;
    imap::connect_as(
        config.proxy_owner(),
        server.host,
        server.port,
        ImapCredentials::XOAuth2 {
            user: user.clone(),
            access_token,
        },
        &connection,
    )
    .await
}

/// Wait in IDLE on `session`, and wake the sync after each burst of pushes,
/// until the connection ends.
async fn listen(
    mut session: Session,
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    timing: Timing,
    account_id: i64,
) -> End {
    // When the pushes of a burst, which came in since the first of them, are
    // told to the sync.
    let mut pending: Option<Instant> = None;
    loop {
        // A change that came together with a push is lost with the
        // interrupt that told of it: look at the settings themselves.
        if !on(settings, actor) {
            if pending.is_some() {
                actor.tell(account_id);
            }
            imap::logout(session).await;
            return End::Off;
        }
        if std::mem::take(&mut actor.catch_up) {
            tracing::debug!(account_id, "Gmail IDLE: checking for mail missed meanwhile");
            let _ = actor.wake.try_send(());
        }
        let due = pending.unwrap_or_else(|| Instant::now() + timing.renew);
        let (interrupt_tx, mut interrupts) = mpsc::channel(1);
        // Ends the wait in IDLE through `interrupts`, so the connection
        // leaves IDLE (DONE) and stays usable.
        let interrupt = async {
            let why = tokio::select! {
                () = tokio::time::sleep_until(due) => Interrupt::Due,
                more = changed(settings, actor) => if !more {
                    Interrupt::Stop
                } else if std::mem::take(&mut actor.back) {
                    Interrupt::Returned
                } else {
                    Interrupt::Changed
                },
            };
            let _ = interrupt_tx.send(why).await;
            std::future::pending::<Infallible>().await
        };
        // Past `due`, so the interrupt ends the wait, not the timer.
        let most = due.saturating_duration_since(Instant::now()) + Duration::from_secs(1);
        let waited = tokio::select! {
            waited = imap::idle_wait(
                session,
                &mut interrupts,
                most,
                |why| matches!(why, Interrupt::Returned),
                None,
            ) => waited,
            never = interrupt => match never {},
        };
        let outcome = match waited {
            Ok((again, outcome)) => {
                session = again;
                outcome
            }
            Err(error) => {
                if pending.is_some() {
                    actor.tell(account_id);
                }
                return End::Dropped(error);
            }
        };
        match outcome {
            IdleOutcome::Activity(change) => {
                tracing::debug!(account_id, ?change, "Gmail IDLE: Gmail pushed a change");
                pending.get_or_insert_with(|| Instant::now() + timing.debounce);
            }
            IdleOutcome::Timeout | IdleOutcome::Command(Interrupt::Due) => {
                if pending.take().is_some() {
                    actor.tell(account_id);
                }
            }
            // The check at the top of the loop ends the connection if it
            // must.
            IdleOutcome::Command(Interrupt::Changed | Interrupt::Returned) => {}
            IdleOutcome::Command(Interrupt::Stop) | IdleOutcome::ChannelClosed => {
                imap::logout(session).await;
                return End::Stopped;
            }
        }
    }
}

#[cfg(test)]
#[path = "idle_tests.rs"]
pub(super) mod tests;
