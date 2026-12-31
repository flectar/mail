//! New Exchange mail in seconds: the streaming notifications of Exchange
//! Web Services as a signal for the account's sync (#809).
//!
//! While the account's push setting is on, this keeps one subscription to
//! the events of every folder of the mailbox, and one connection the server
//! keeps open for up to 30 minutes and sends each batch of events on, the
//! kind Microsoft recommends for most apps ("Notification subscriptions,
//! mailbox events, and EWS in Exchange"). Events only say which folders
//! changed. After a short wait that joins the events of a burst, the sync
//! runs a pass of those folders, which reads what changed as every pass
//! does ("Mailbox synchronization and EWS in Exchange"). The check at the
//! account's interval stays, for whatever events miss.
//!
//! A new subscription is followed by a pass of everything, as only events
//! from after it come. So is a connection that broke, as the events the
//! server sent on it may be lost. One the server ended once its time was up
//! is made again at once with the same subscription, whose events wait on
//! the server meanwhile. Requests go to the Mailbox server that keeps the
//! subscription ([`Client::with_affinity`]).
//!
//! The connection waits only while the account is signed in and the app is
//! in front, as Gmail's IDLE does. The subscription outlives a time in the
//! background, so the events of that time come with the next connection,
//! unless the server let it go meanwhile. Turning push off ends it. A wait
//! the server asked for, as when it's busy, holds for the signal as for the
//! rest of the account.

use super::connect;
use crate::connectivity::Returned;
use crate::error::{CoreError, Result};
use crate::exchange::Client;
use crate::exchange::notifications::{Changes, Events, MOST_MINUTES, Trouble};
use crate::models::{AccountConfig, AccountSettings};
use crate::sync::engine::{SyncCtx, note_limit};
use crate::sync::pacing;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// How long the signal waits, before and between connections.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Events that come this soon after the first one join it in one pass,
    /// as Microsoft advises for the bursts one change makes.
    debounce: Duration,
    /// How long the server keeps a connection for events open, in minutes.
    minutes: u8,
    /// Without a word from the server for this long, the connection counts
    /// as gone. It sends a status event while nothing happens, which the EWS
    /// Managed API expects every 45 seconds and waits twice as long for.
    stall: Duration,
    /// A connection that stayed up this long, and on which the server sent
    /// something, worked: if it ends, it's made again after `reconnect`, not
    /// after a wait for a failure.
    steady: Duration,
    reconnect: Duration,
    /// The wait after a failed connection, doubled after each failure that
    /// follows, up to `failed_most`.
    failed_first: Duration,
    failed_most: Duration,
    /// The same, after the server refused the sign-in.
    refused_first: Duration,
    refused_most: Duration,
}

const TIMING: Timing = Timing {
    debounce: Duration::from_secs(2),
    minutes: MOST_MINUTES,
    stall: Duration::from_secs(90),
    steady: Duration::from_secs(60),
    reconnect: Duration::from_secs(2),
    failed_first: Duration::from_secs(30),
    failed_most: pacing::FAILURE_MOST,
    refused_first: pacing::REFUSED_FIRST,
    refused_most: pacing::REFUSED_MOST,
};

/// How long after the network came back the server's next word may take: its
/// status event, and some to spare.
const NEXT_WORD: Duration = Duration::from_secs(50);

/// How long ending a subscription may take, once push went off.
const UNSUBSCRIBE_WAIT: Duration = Duration::from_secs(30);

/// What a pass syncs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Scope {
    /// The folder tree and every folder the account syncs.
    Everything,
    /// The folder tree and the folders whose values changed (see
    /// [`super::values`]), and those events named in any case.
    Check(Changes),
    /// The folders events named, by id, and the tree when they said it
    /// changed.
    Pushed(Changes),
}

impl Scope {
    /// What this and `other` cover together.
    pub(super) fn and(self, other: Scope) -> Scope {
        match (self, other) {
            (Scope::Everything, _) | (_, Scope::Everything) => Scope::Everything,
            (Scope::Pushed(mut changes), Scope::Pushed(more)) => {
                changes.add(more);
                Scope::Pushed(changes)
            }
            (Scope::Check(mut changes), Scope::Check(more) | Scope::Pushed(more))
            | (Scope::Pushed(mut changes), Scope::Check(more)) => {
                changes.add(more);
                Scope::Check(changes)
            }
        }
    }

    /// Whether the pass reads the folder tree's changes.
    pub(super) fn tree(&self) -> bool {
        match self {
            Scope::Everything | Scope::Check(_) => true,
            Scope::Pushed(changes) => changes.tree,
        }
    }

    /// Whether the pass syncs the folder whose id is `ews_id`.
    pub(super) fn covers(&self, ews_id: &str) -> bool {
        match self {
            Scope::Everything | Scope::Check(_) => true,
            Scope::Pushed(changes) => changes.folders.contains(ews_id),
        }
    }

    /// Whether the pass asks about that folder whatever its values are.
    pub(super) fn names(&self, ews_id: &str) -> bool {
        match self {
            Scope::Everything => true,
            Scope::Check(changes) | Scope::Pushed(changes) => changes.folders.contains(ews_id),
        }
    }

    /// Whether the pass has nothing to do.
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Scope::Pushed(changes) if changes.is_empty())
    }
}

/// What the events told since the sync last looked, which the signal and
/// the sync share.
#[derive(Debug, Default)]
pub(super) struct Pushed {
    pub(super) changes: Changes,
    /// The sync must look at everything, as events may be missing.
    everything: bool,
}

pub(super) type Shared = Arc<Mutex<Pushed>>;

/// What the sync looks at when the signal wakes it, which it takes.
pub(super) fn take(shared: &Shared) -> Scope {
    let mut pushed = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let pushed = std::mem::take(&mut *pushed);
    if pushed.everything {
        Scope::Everything
    } else {
        Scope::Pushed(pushed.changes)
    }
}

/// Forget what the events told so far, as a pass of everything covers it.
pub(super) fn forget(shared: &Shared) {
    *shared.lock().unwrap_or_else(PoisonError::into_inner) = Pushed::default();
}

/// Why a connection for events ended.
#[derive(Debug)]
enum End {
    /// The account's sync stopped.
    Stopped,
    /// The push setting went off, the account needs a new sign-in, or the
    /// app left the front.
    Off,
    /// The server ended the connection once its time was up.
    Closed,
    /// The server let the subscription go, or lost events: a new one takes
    /// its place.
    Lost(String),
    /// The subscription or its connection could not be made.
    Failed(CoreError),
    /// The connection worked, then broke.
    Dropped(CoreError),
}

/// The account's sync, as the signal sees it.
struct Actor {
    /// Starts the sync's pass of what `pushed` holds. A full queue already
    /// has it start.
    wake: mpsc::Sender<()>,
    pushed: Shared,
    /// True once a pass reached the server, so the sign-in works; false
    /// while the account needs a new sign-in. The sync drops the sender
    /// when it ends.
    signed_in: watch::Receiver<bool>,
    /// Whether the app is in front of the user ([`crate::foreground`]).
    in_front: watch::Receiver<bool>,
    /// Events can have been missed: the subscription is new, or a
    /// connection broke. The next connection starts with a pass of
    /// everything.
    catch_up: bool,
    /// Tells that the network came back, and whether it did since that was
    /// last looked at.
    returned: Returned,
    back: bool,
}

impl Actor {
    /// Keep what events told, for the sync.
    fn note(&self, changes: Changes) {
        self.pushed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .changes
            .add(changes);
    }

    /// Tell the sync to look at what events told.
    fn tell(&self, account_id: i64) {
        tracing::debug!(
            account_id,
            "Exchange push: the mailbox changed, syncing now"
        );
        let _ = self.wake.try_send(());
    }

    /// Have the sync look at everything.
    fn look_everywhere(&self, account_id: i64) {
        tracing::debug!(
            account_id,
            "Exchange push: checking for changes missed meanwhile"
        );
        self.pushed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .everything = true;
        let _ = self.wake.try_send(());
    }
}

/// A subscription and the client that made it, which keeps its requests on
/// the Mailbox server it's on.
struct Subscription {
    client: Client,
    id: String,
}

/// Whether the account wants the signal: the push setting is on, and the
/// account is signed in. Marks both as seen.
fn wanted(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    let push = pacing::push(&settings.borrow_and_update());
    let signed_in = *actor.signed_in.borrow_and_update();
    push && signed_in
}

/// Whether the signal may keep a connection now: the account wants it, and
/// the app is in front. Marks all it reads as seen.
fn on(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    let in_front = *actor.in_front.borrow_and_update();
    wanted(settings, actor) && in_front
}

/// Once the settings, whether the account is signed in, or whether the app
/// is in front changed, or the network came back. False when the sync
/// stopped.
async fn changed(settings: &mut watch::Receiver<AccountSettings>, actor: &mut Actor) -> bool {
    tokio::select! {
        changed = settings.changed() => changed.is_ok(),
        changed = actor.signed_in.changed() => changed.is_ok(),
        changed = actor.in_front.changed() => changed.is_ok(),
        () = actor.returned.wait() => {
            actor.back = true;
            true
        }
    }
}

/// Wakes the account's sync, through `wake`, with the folders the server's
/// events named in `pushed`. Subscribes only while `signed_in` is true: once
/// a pass of the sync reached the server, so it signs in only with
/// credentials that work and after the accounts that start together took
/// their turns. Ends when the sync ends, which drops the sender of
/// `signed_in`.
pub(super) async fn run(
    ctx: SyncCtx,
    config: AccountConfig,
    settings: watch::Receiver<AccountSettings>,
    signed_in: watch::Receiver<bool>,
    wake: mpsc::Sender<()>,
    pushed: Shared,
) {
    let actor = Actor {
        wake,
        pushed,
        signed_in,
        in_front: crate::foreground::watch(),
        catch_up: false,
        returned: ctx.pace.returned(config.id),
        back: false,
    };
    run_with(ctx, config, settings, actor, TIMING).await
}

async fn run_with(
    ctx: SyncCtx,
    config: AccountConfig,
    mut settings: watch::Receiver<AccountSettings>,
    mut actor: Actor,
    timing: Timing,
) {
    let account_id = config.id;
    let mut subscription: Option<Subscription> = None;
    let mut asks = ctx.pace.asked(account_id);
    let mut failures = 0u32;
    let mut refusals = 0u32;
    loop {
        if !wait_until_on(&mut settings, &mut actor, &mut subscription, account_id).await {
            return;
        }
        // A wait the server asked for holds for every connection of the
        // account.
        if let Some(asked) = ctx.pace.account(account_id).paused() {
            let left = asked.until.saturating_duration_since(Instant::now());
            if !pause(left, false, &mut settings, &mut actor, &mut asks).await {
                return;
            }
            continue;
        }
        let started = Instant::now();
        // A return or a check someone asks for during the attempt brings the
        // next one.
        actor.returned.take();
        asks.take();
        actor.back = false;
        let (end, heard) = connect_and_listen(
            &ctx,
            &config,
            &mut subscription,
            &mut settings,
            &mut actor,
            timing,
        )
        .await;
        // What was asked for while the connection lived needed no new one.
        if heard {
            asks.take();
        }
        // A proxy that holds the answer back lets nothing through.
        let steady = heard && started.elapsed() >= timing.steady;
        let turned_down = matches!(
            end,
            End::Failed(CoreError::Auth(_) | CoreError::NeedsReauth)
        );
        let wait = match end {
            End::Stopped => return,
            End::Off => {
                failures = 0;
                refusals = 0;
                continue;
            }
            // Its events wait on the server for the next connection.
            End::Closed if steady => {
                failures = 0;
                refusals = 0;
                continue;
            }
            End::Closed => retry_wait(timing.failed_first, timing.failed_most, &mut failures),
            End::Lost(code) => {
                tracing::debug!(account_id, code, "Exchange push: the subscription is gone");
                subscription = None;
                if steady {
                    failures = 0;
                    refusals = 0;
                    timing.reconnect
                } else {
                    retry_wait(timing.failed_first, timing.failed_most, &mut failures)
                }
            }
            End::Dropped(error) => {
                tracing::debug!(account_id, %error, "Exchange push: the connection dropped");
                note_limit(&ctx, account_id, &error);
                actor.catch_up = true;
                if steady {
                    failures = 0;
                    refusals = 0;
                    timing.reconnect
                } else {
                    retry_wait(timing.failed_first, timing.failed_most, &mut failures)
                }
            }
            // Only logged: the account checks at its interval meanwhile, and
            // its sync tells of trouble with the server itself.
            End::Failed(error @ (CoreError::Auth(_) | CoreError::NeedsReauth)) => {
                tracing::debug!(account_id, %error, "Exchange push: the server refused the sign-in");
                retry_wait(timing.refused_first, timing.refused_most, &mut refusals)
            }
            End::Failed(error) => {
                tracing::debug!(account_id, %error, "Exchange push: could not connect");
                // The account's sync keeps a wait the server asked for too.
                note_limit(&ctx, account_id, &error);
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

/// The wait after `failures` failures in a row, `first` doubled after each,
/// up to `most`. Counts this failure.
fn retry_wait(first: Duration, most: Duration, failures: &mut u32) -> Duration {
    let wait = pacing::doubled(first, most, *failures);
    *failures = failures.saturating_add(1);
    wait
}

/// Wait until the push setting is on, the account is signed in and the app
/// is in front. A subscription the account no longer wants is let go: ended
/// when push went off, and forgotten while the account needs a new sign-in,
/// which the server would refuse. False when the sync stopped.
async fn wait_until_on(
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    subscription: &mut Option<Subscription>,
    account_id: i64,
) -> bool {
    loop {
        if on(settings, actor) {
            return true;
        }
        if !wanted(settings, actor)
            && let Some(old) = subscription.take()
            && *actor.signed_in.borrow()
        {
            let ended = tokio::time::timeout(UNSUBSCRIBE_WAIT, old.client.unsubscribe(&old.id));
            match ended.await {
                Ok(Ok(())) => tracing::debug!(account_id, "Exchange push: ended the subscription"),
                Ok(Err(error)) => {
                    tracing::debug!(account_id, %error, "Exchange push: could not end the subscription");
                }
                Err(_) => {
                    tracing::debug!(
                        account_id,
                        "Exchange push: ending the subscription took too long"
                    );
                }
            }
        }
        if !changed(settings, actor).await {
            return false;
        }
    }
}

/// Wait `wait`, or less when the push setting goes off or the account needs
/// a new sign-in. So do the network's return and a check someone asked for,
/// unless the server `turned_down` the sign-in. False when the sync stopped.
async fn pause(
    wait: Duration,
    turned_down: bool,
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    asks: &mut Returned,
) -> bool {
    let failed = Instant::now();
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
                if back || !wanted(settings, actor) {
                    return true;
                }
            }
        }
    }
}

/// Subscribe unless subscribed, open the connection for events, and tell the
/// sync of them until the connection ends. The subscription stays for the
/// next connection unless the server let it go. Also says whether the
/// server sent anything on the connection.
async fn connect_and_listen(
    ctx: &SyncCtx,
    config: &AccountConfig,
    subscription: &mut Option<Subscription>,
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    timing: Timing,
) -> (End, bool) {
    let account_id = config.id;
    let kept = match subscription.take() {
        Some(kept) => kept,
        None => match subscribe(ctx, config).await {
            Ok(kept) => {
                // Only the events from now on come.
                actor.catch_up = true;
                kept
            }
            Err(error) => return (End::Failed(error), false),
        },
    };
    let opened = kept.client.events(&kept.id, timing.minutes).await;
    let events = match opened {
        Ok(events) => events,
        // A server that turned the subscription down in a way of its own
        // gets a new one next time. Others keep it, as it lives on the
        // server.
        Err(error @ CoreError::Exchange(_)) => return (End::Failed(error), false),
        Err(error) => {
            *subscription = Some(kept);
            return (End::Failed(error), false);
        }
    };
    *subscription = Some(kept);
    tracing::debug!(account_id, "Exchange push: waiting for changes");
    if std::mem::take(&mut actor.catch_up) {
        actor.look_everywhere(account_id);
    }
    listen(events, settings, actor, timing, account_id).await
}

/// A subscription to the events of every folder of the account's mailbox,
/// on the Mailbox server that has it.
async fn subscribe(ctx: &SyncCtx, config: &AccountConfig) -> Result<Subscription> {
    let client = connect(ctx, config).await?.with_affinity(&config.email)?;
    let id = client.subscribe().await?;
    Ok(Subscription { client, id })
}

/// Tell the sync of the events that come on `events`, each burst after
/// `timing.debounce`, until the connection ends. Also says whether the
/// server sent anything.
async fn listen(
    mut events: Events,
    settings: &mut watch::Receiver<AccountSettings>,
    actor: &mut Actor,
    timing: Timing,
    account_id: i64,
) -> (End, bool) {
    let stall = crate::net::timeouts::scaled(timing.stall);
    // When the events of a burst, which came in since the first of them,
    // are told to the sync.
    let mut pending: Option<Instant> = None;
    let mut heard = None;
    let since = Instant::now();
    // After the network came back the connection may be dead, which shows
    // once the server's next word is overdue.
    let mut proof: Option<Instant> = None;
    let end = loop {
        if !on(settings, actor) {
            break End::Off;
        }
        if std::mem::take(&mut actor.back) {
            proof = Some(Instant::now() + crate::net::timeouts::scaled(NEXT_WORD));
        }
        let quiet = stall.saturating_sub(heard.unwrap_or(since).elapsed());
        let quiet = proof.map_or(quiet, |by| {
            quiet.min(by.saturating_duration_since(Instant::now()))
        });
        tokio::select! {
            notice = events.next(quiet) => {
                let notice = match notice {
                    Ok(Some(notice)) => notice,
                    Ok(None) => break End::Dropped(CoreError::Network(
                        "the server ended the connection for events without closing it".into(),
                    )),
                    // The subscription's client keeps other connections
                    // from before, so a new one takes its place.
                    Err(_) if proof.is_some_and(|by| by <= Instant::now()) => {
                        break End::Lost("no word since the network came back".into());
                    }
                    Err(error) => break End::Dropped(error),
                };
                heard = Some(Instant::now());
                proof = None;
                if !notice.changes.is_empty() {
                    tracing::debug!(account_id, changes = ?notice.changes, "Exchange push: the server told of changes");
                    actor.note(notice.changes);
                    pending.get_or_insert_with(|| Instant::now() + timing.debounce);
                }
                match notice.trouble {
                    Some(Trouble::Lost(code)) => break End::Lost(code),
                    // A new subscription, and the pass of everything that
                    // follows it, as Microsoft advises.
                    Some(Trouble::Missed) => break End::Lost("ErrorMissedNotificationEvents".into()),
                    Some(Trouble::Replaced) => break End::Dropped(CoreError::Exchange(
                        "another connection took over the subscription's events".into(),
                    )),
                    Some(Trouble::Failed(problem)) => break End::Dropped(events.error(problem)),
                    None if notice.closed => break End::Closed,
                    None => {}
                }
            }
            () = tokio::time::sleep_until(pending.unwrap_or_else(Instant::now)), if pending.is_some() => {
                pending = None;
                actor.tell(account_id);
            }
            more = changed(settings, actor) => if !more {
                return (End::Stopped, heard.is_some());
            },
        }
    };
    // What came is told now rather than lost with the connection.
    if pending.is_some() {
        actor.tell(account_id);
    }
    (end, heard.is_some())
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
