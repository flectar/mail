//! Gmail bodies downloaded ahead of time.
//!
//! A Gmail body was fetched only when its message was opened, so opening new
//! mail waited on Google (16 s seen for one reply). IMAP accounts have a
//! background body backfill (`engine::run_backfill_pool`); this is the Gmail
//! counterpart. Once the metadata backfill is done it walks messages without a
//! body, Inbox first and newest first, within the account's mail history, and
//! stores them the same way an open does. The sync wakes it when it reached
//! Gmail, so new mail's bodies follow it in.
//!
//! Gmail counts every request against a quota of units a user spends in a
//! minute, and a whole message costs 60 of them (see [`cost`]). The walk only
//! spends what the account's other requests of that minute leave of
//! [`cost::BACKGROUND_MINUTE`], so opening mail, sync and the app on the
//! user's other devices keep the rest. The bodies come in groups that are
//! stored together, and the device rests between them.

use super::all_mail::{self, AllMail};
use super::{GMAIL_API, GmailApi, HydratedBody, SyncCtx, cost, hydrate_at, store_hydrated_bodies};
use crate::db::repo::{self, messages::GmailQueued};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{AccountConfig, AccountSettings, DownloadPolicy, now_ms};
use crate::sync::engine::{
    note_limit, record_content_failure_details, reserve_background_body_bytes,
};
use crate::sync::pacing::{AccountPace, Backoff};
use crate::sync::rest::more_to_download;
use crate::waiting::large_step;
use futures::stream::{FuturesUnordered, StreamExt};
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// The time each body takes of the minute, so that a group's ends before the
/// next one: 1.8 s.
const SPACING: Duration = Duration::from_millis(
    60_000 * cost::MESSAGES_GET_CONTENT as u64 / cost::BACKGROUND_MINUTE as u64,
);
/// Bodies looked up at a time, which come together. Three such groups fit in
/// what a minute has for them.
const GROUP: usize = 11;
/// How many of them come at a time.
const PLACES: usize = 3;
/// The largest message that comes beside others. With three of them that is
/// no more memory than a large one takes on its own.
const SHARE: i64 = 5 * 1024 * 1024;
/// What came is stored before the end of its group from this many bytes on.
const BYTES: usize = 1024 * 1024;
/// How long a group waits until the minute has room for all of it. Then those
/// come that there is room for.
const PATIENCE: Duration = Duration::from_secs(60);
/// How often to look for missing bodies while mail changes, or when the walk
/// stopped and nothing woke it.
const IDLE_INTERVAL: Duration = Duration::from_secs(60);
/// Messages larger than this, attachments included, wait for an open: a
/// message that carries another downloads whole (#455).
const MAX_MESSAGE_BYTES: i64 = DownloadPolicy::LARGEST_ATTACHMENT;

pub(super) async fn run(
    ctx: SyncCtx,
    config: AccountConfig,
    settings_rx: watch::Receiver<AccountSettings>,
    nudges: mpsc::Receiver<()>,
) {
    run_at(ctx, config, settings_rx, nudges, GMAIL_API).await
}

/// [`run`] with the mailbox API at `base`.
async fn run_at(
    ctx: SyncCtx,
    config: AccountConfig,
    mut settings_rx: watch::Receiver<AccountSettings>,
    mut nudges: mpsc::Receiver<()>,
    base: &str,
) {
    let account_id = config.id;
    let api = match GmailApi::new(ctx.clone(), config.clone()) {
        Ok(api) => api,
        Err(error) => {
            tracing::error!(account_id, %error, "could not create Gmail prefetch");
            return;
        }
    };
    let pace = ctx.pace.account(account_id);
    // Waits after the walk stopped on something other than the quota.
    let mut failures = Backoff::default();
    let mut delay = IDLE_INTERVAL;
    let mut writes = ctx.db.writes();
    // Set while no body is left to download: when the next that failed gets
    // another try, if one does.
    let mut none_left: Option<Option<i64>> = None;
    // The trial: once more than a group is missing, all mail is asked first.
    let mut all_mail = all_mail::Again::default();
    loop {
        let soonest = Instant::now() + delay;
        let look = async {
            if let Some(retry_at) = none_left.take() {
                more_to_download(&mut writes, retry_at).await;
            }
            tokio::time::sleep_until(soonest).await;
        };
        tokio::select! {
            () = look => {}
            nudge = nudges.recv() => if nudge.is_none() {
                return; // the sync stopped: account removed / shutdown
            },
            changed = settings_rx.changed() => if changed.is_err() {
                return;
            },
        }
        delay = IDLE_INTERVAL;
        if !wanted(&ctx, &settings_rx) {
            continue;
        }
        // Gmail asked the account to wait; asking again can make it longer.
        if let Some(pause) = pace.paused() {
            delay = until(pause.until);
            continue;
        }
        let since = settings_rx.borrow().mail_history.cutoff_ms_at(now_ms());
        writes.mark_unchanged();
        let queue = ctx
            .db
            .read(move |conn| {
                let queue = queue(conn, account_id, since, GROUP)?;
                let retry_at = repo::messages::next_content_retry(conn, account_id, now_ms())?;
                Ok((queue, retry_at, headers_in(conn, account_id)?))
            })
            .await;
        let (queue, retry_at, headers_in) = match queue {
            Ok(queue) => queue,
            Err(error) => {
                tracing::warn!(account_id, %error, "Gmail prefetch: lookup failed");
                continue;
            }
        };
        if queue.is_empty() {
            // Until then the texts are still to come, and need it.
            if headers_in {
                all_mail::forget(account_id);
            }
            none_left = Some(retry_at);
            continue;
        }
        if queue.len() == GROUP && all_mail.is_due() {
            match large_step(from_all_mail(&ctx, &config, &settings_rx, since)).await {
                // Those that are still missing come from the API.
                Ok(0) => all_mail.has_no_more(),
                Ok(_) => all_mail.worked(),
                Err(error) => all_mail.failed(&error),
            }
            delay = Duration::ZERO;
            continue;
        }
        // The account's own requests come first.
        let fits = room(&pace, queue.len()).await;
        let next_group = Instant::now() + SPACING * fits as u32;
        let mut walk = Walk::default();
        let mut rest = queue.into_iter().take(fits).peekable();
        let mut downloads = FuturesUnordered::new();
        let mut alone = false;
        let mut came = Vec::new();
        let mut bytes = 0;
        loop {
            while walk.stop.is_none()
                && downloads.len() < PLACES
                && let Some(next) = rest.peek()
            {
                let large = next.size > SHARE;
                if !downloads.is_empty() && (alone || large) {
                    break;
                }
                if !wanted(&ctx, &settings_rx) || pace.paused().is_some() {
                    walk.stop = Some(Duration::ZERO);
                    break;
                }
                alone = large;
                if let Some(next) = rest.next() {
                    downloads.push(fetch(&ctx, &config, &api, base, next));
                }
            }
            let Some((message, fetched)) = downloads.next().await else {
                break;
            };
            match fetched {
                Ok(body) => {
                    super::trial::messages(0, 1);
                    bytes += body.kept_bytes();
                    came.push((message.gm_msgid, body));
                    if bytes >= BYTES {
                        bytes = 0;
                        walk.store(&ctx, &config, std::mem::take(&mut came)).await;
                    }
                }
                Err(error) => match outcome(&error) {
                    // Those under way still come, and no other starts.
                    Outcome::Limited => {
                        tracing::debug!(account_id, %error, "Gmail prefetch: asked to wait");
                        walk.stop = Some(
                            note_limit(&ctx, account_id, &error)
                                .map_or(IDLE_INTERVAL, |pause| until(pause.until)),
                        );
                    }
                    Outcome::Later => {
                        tracing::debug!(account_id, %error, "Gmail prefetch: paused");
                        walk.pause(failures.after(&error).duration);
                    }
                    Outcome::Skip => {
                        tracing::warn!(
                            account_id,
                            message_id = message.message_id,
                            %error,
                            "Gmail prefetch: a body didn't download"
                        );
                        walk.failed.push((message.message_id, error.to_string()));
                        walk.last_error = Some(error);
                    }
                },
            }
        }
        drop(downloads);
        walk.store(&ctx, &config, came).await;
        if let Some(error) = walk.not_stored.take() {
            tracing::warn!(account_id, %error, "Gmail prefetch: could not store bodies");
            walk.pause(failures.after(&error).duration);
        }
        // Each waits as a body that failed does, and comes when it's opened.
        if let Err(error) = record_content_failure_details(&ctx, walk.failed).await {
            tracing::warn!(account_id, %error, "Gmail prefetch: could not note failures");
        }
        delay = match (walk.stop, walk.last_error) {
            (Some(wait), _) => wait,
            // Nothing in a whole batch downloaded: more likely the account
            // than its messages, such as Gmail turned off by its domain.
            (None, Some(error)) if walk.stored == 0 => {
                failures.after(&error).duration.max(IDLE_INTERVAL)
            }
            // Bodies may still wait.
            _ => {
                failures.reset();
                until(next_group)
            }
        };
    }
}

/// Brings what is missing over IMAP, as far as it comes this way, and says
/// how much that was.
async fn from_all_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    settings: &watch::Receiver<AccountSettings>,
    since: Option<i64>,
) -> Result<usize> {
    let bring = Bring {
        ctx,
        config,
        settings,
        since,
        taken: Default::default(),
        over: Default::default(),
    };
    let all = AllMail::open(ctx, config).await?;
    let other = async {
        // A second connection is worth its sign-in for more than one group.
        if std::env::var_os("FLECTAR_TRIAL_ONE").is_some()
            || bring.missing(all_mail::GROUP + 1).await? <= all_mail::GROUP
        {
            return Ok(0);
        }
        match AllMail::open(ctx, config).await {
            Ok(all) => bring.texts(all).await,
            // The first one brings everything.
            Err(error) => {
                tracing::debug!(%error, "no second connection");
                super::trial::count("second connections that didn't open", 1);
                Ok(0)
            }
        }
    };
    let (one, other) = tokio::join!(bring.texts(all), other);
    Ok(one? + other?)
}

/// What the connections that bring texts share.
struct Bring<'a> {
    ctx: &'a SyncCtx,
    config: &'a AccountConfig,
    settings: &'a watch::Receiver<AccountSettings>,
    since: Option<i64>,
    /// The messages that a connection is at, and those left to the API.
    taken: tokio::sync::Mutex<HashSet<i64>>,
    /// One of them failed, and the other stops after its group.
    over: AtomicBool,
}

impl Bring<'_> {
    async fn queue(&self, limit: usize) -> Result<Vec<GmailQueued>> {
        let (account_id, since) = (self.config.id, self.since);
        let read = self
            .ctx
            .db
            .read(move |conn| queue(conn, account_id, since, limit));
        read.await
    }

    /// How many texts are missing, up to `most`.
    async fn missing(&self, most: usize) -> Result<usize> {
        Ok(self.queue(most).await?.len())
    }

    /// The next messages that no connection is at.
    async fn next(&self) -> Result<Vec<GmailQueued>> {
        // Held until the queue is read, so that a text stored meanwhile
        // counts as taken or is no longer in it.
        let mut taken = self.taken.lock().await;
        let mut next = self.queue(all_mail::GROUP + taken.len()).await?;
        next.retain(|message| !taken.contains(&message.message_id));
        next.truncate(all_mail::GROUP);
        taken.extend(next.iter().map(|message| message.message_id));
        Ok(next)
    }

    /// Brings texts over the connection `all` until none is left, and says
    /// how many.
    async fn texts(&self, mut all: AllMail) -> Result<usize> {
        let mut stored = 0;
        while wanted(self.ctx, self.settings) && !self.over.load(Ordering::Relaxed) {
            match self.group(&mut all).await {
                Ok(None) => break,
                Ok(Some(count)) => stored += count,
                Err(error) => {
                    self.over.store(true, Ordering::Relaxed);
                    all.hang_up().await;
                    return Err(error);
                }
            }
        }
        all.close().await;
        Ok(stored)
    }

    /// Brings one group and says how many came, or None without one.
    async fn group(&self, all: &mut AllMail) -> Result<Option<usize>> {
        let next = self.next().await?;
        if next.is_empty() {
            return Ok(None);
        }
        let mut done: HashSet<i64> = next.iter().map(|message| message.message_id).collect();
        let mut walk = Walk::default();
        let texts = large_step(all.texts(self.ctx, self.config, next, &mut walk)).await;
        if let Some(error) = walk.not_stored {
            return Err(error);
        }
        // Those left to the API stay taken, so that no one asks again.
        for message in texts? {
            done.remove(&message.message_id);
        }
        // A text that neither came nor was left would come round forever.
        if walk.stored > 0 {
            let mut taken = self.taken.lock().await;
            taken.retain(|id| !done.contains(id));
        }
        Ok(Some(walk.stored))
    }
}

/// One group's walk: what it stored and why it stopped.
#[derive(Default)]
pub(super) struct Walk {
    stored: usize,
    failed: Vec<(i64, String)>,
    last_error: Option<CoreError>,
    /// What went wrong with storing what came.
    not_stored: Option<CoreError>,
    /// The walk stopped early, and the next looks this much later.
    stop: Option<Duration>,
}

impl Walk {
    pub(super) async fn store(
        &mut self,
        ctx: &SyncCtx,
        config: &AccountConfig,
        bodies: Vec<(String, HydratedBody)>,
    ) {
        if bodies.is_empty() {
            return;
        }
        let count = bodies.len();
        match large_step(store_hydrated_bodies(ctx, config, bodies)).await {
            Ok((thread_ids, _)) => {
                self.stored += count;
                if !thread_ids.is_empty() {
                    ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
                }
            }
            Err(error) => self.not_stored = Some(error),
        }
    }

    /// Stops for as long, unless it stopped already.
    fn pause(&mut self, wait: Duration) {
        self.stop.get_or_insert(wait.max(IDLE_INTERVAL));
    }
}

/// Waits until the minute has room for `wanted` bodies beside what the
/// account's other requests spent of it, and says for how many it has.
pub(super) async fn room(pace: &AccountPace, wanted: usize) -> usize {
    let at = |bodies: usize| {
        let units = cost::MESSAGES_GET_CONTENT * bodies as u32;
        pace.room_at(units, cost::BACKGROUND_MINUTE)
    };
    let enough = Instant::now() + PATIENCE;
    loop {
        // The clock is read last: what has room now is told as of now.
        let all = at(wanted);
        let now = Instant::now();
        if all <= now {
            return wanted;
        }
        if now < enough {
            tokio::time::sleep_until(all.min(enough)).await;
        } else if let Some(some) = (1..wanted).rev().find(|some| at(*some) <= Instant::now()) {
            return some;
        } else {
            tokio::time::sleep_until(at(1)).await;
        }
    }
}

/// Whether bodies download ahead of time now: the account's setting wants
/// them, as with the IMAP backfill (#253), and a metered connection doesn't
/// hold downloads back.
pub(super) fn wanted(ctx: &SyncCtx, settings: &watch::Receiver<AccountSettings>) -> bool {
    settings.borrow().download != DownloadPolicy::Headers && !ctx.metered.downloads_wait()
}

/// Whether the first sync has all headers. The texts wait for that.
fn headers_in(conn: &rusqlite::Connection, account_id: i64) -> Result<bool> {
    let done = conn
        .query_row(
            "SELECT backfill_done FROM gmail_sync_state WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(done.unwrap_or(false))
}

/// The next bodies to download. None while the account needs signing in
/// again: the sync asks for that, and wakes the walk once it reaches Gmail.
pub(super) fn queue(
    conn: &rusqlite::Connection,
    account_id: i64,
    since: Option<i64>,
    limit: usize,
) -> Result<Vec<GmailQueued>> {
    let signed_out = repo::accounts::get(conn, account_id)?
        .is_none_or(|account| account.sync_state == "needs_reauth");
    if signed_out {
        return Ok(Vec::new());
    }
    repo::messages::gmail_body_download_queue(
        conn,
        account_id,
        since,
        MAX_MESSAGE_BYTES,
        limit as i64,
    )
}

/// Downloads a message whole as an open does, so a message with a forwarded
/// message inside keeps its content (#455).
async fn fetch(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    message: GmailQueued,
) -> (GmailQueued, Result<HydratedBody>) {
    let _memory = reserve_background_body_bytes(message.size.max(0) as u64).await;
    let body = async {
        let resource = api.message_full_at(base, &message.gm_msgid).await?;
        hydrate_at(ctx, config, api, base, &resource, false).await
    };
    let body = body.await;
    (message, body)
}

/// What a failed download means for the walk.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Gmail asked to slow down: the account waits as long as it said.
    Limited,
    /// The network, the sign-in or this device is in the way, not the
    /// message: the walk stops for now.
    Later,
    /// Something about this message: the walk goes on without it.
    Skip,
}

fn outcome(error: &CoreError) -> Outcome {
    match error {
        CoreError::RateLimited { .. } => Outcome::Limited,
        // Gmail no longer has it, it doesn't parse, or Gmail turned the
        // request down.
        CoreError::NotFound(_)
        | CoreError::Mime(_)
        | CoreError::ResponseTooLarge { .. }
        | CoreError::Other(_) => Outcome::Skip,
        // Such as no connection, a sign-in to renew, or a full disk.
        _ => Outcome::Later,
    }
}

/// How long until `instant`.
fn until(instant: Instant) -> Duration {
    instant.saturating_duration_since(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::gmail::search_tests::{stand_in_answering, stand_in_holding};
    use crate::sync::gmail::tests::gmail_account;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    fn limited() -> CoreError {
        CoreError::RateLimited {
            service: "Gmail".into(),
            kind: crate::error::LimitKind::Requests,
            retry_after: None,
            detail: "userRateLimitExceeded".into(),
        }
    }

    #[test]
    fn quota_waits_message_trouble_skips_and_the_rest_stops_the_walk() {
        assert_eq!(outcome(&limited()), Outcome::Limited);
        for skipped in [
            CoreError::NotFound("Gmail resource: Not Found".into()),
            CoreError::Mime("too many parts".into()),
            CoreError::Other("Gmail 400 Bad Request: Invalid id value".into()),
        ] {
            assert_eq!(outcome(&skipped), Outcome::Skip, "{skipped}");
        }
        for later in [
            CoreError::Offline,
            CoreError::Network("Gmail 503 Service Unavailable: backendError".into()),
            CoreError::NeedsReauth,
            CoreError::Auth("invalid_grant".into()),
            CoreError::Io(std::io::Error::other("No space left on device")),
            CoreError::Db(rusqlite::Error::InvalidQuery),
        ] {
            assert_eq!(outcome(&later), Outcome::Later, "{later}");
        }
    }

    #[test]
    fn bodies_take_a_third_of_the_quota() {
        assert_eq!(cost::BACKGROUND_MINUTE, 2_000);
        assert_eq!(SPACING, Duration::from_millis(1_800));
        // At most 33 bodies a minute, about 2,000 an hour.
        assert_eq!(60_000 / SPACING.as_millis(), 3 * GROUP as u128);
    }

    /// Gmail account 1 with its metadata in: `m3` in the Inbox, then `m2`
    /// and `m1` archived, newest first; Spam's `m9`, a body already kept and
    /// a message too large wait. The mail is from 1970, so the account keeps
    /// its whole history.
    async fn queued_account() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
        let (dir, ctx, mut config) = gmail_account().await;
        config.settings.mail_history = crate::models::MailHistory::All;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO gmail_sync_state (account_id, generation, backfill_done, updated_at)
                       VALUES (1, 1, 1, 0);
                     INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 's');
                     INSERT INTO messages (
                       id, account_id, thread_id, folder_id, subject, from_addr, date,
                       body_state, gm_msgid, size
                     ) VALUES
                       (1, 1, 1, 3, 'old', 'a@mail.example', 100, 'none', 'm1', 400),
                       (2, 1, 1, 3, 'new', 'a@mail.example', 300, 'none', 'm2', 400),
                       (3, 1, 1, 1, 'inbox', 'a@mail.example', 200, 'none', 'm3', 400),
                       (4, 1, 1, 3, 'kept', 'a@mail.example', 400, 'cached', 'm4', 400),
                       (5, 1, 1, 2, 'spam', 'a@mail.example', 500, 'none', 'm9', 400),
                       (6, 1, 1, 3, 'huge', 'a@mail.example', 600, 'none', 'm6', 99999999);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        (dir, ctx, config)
    }

    fn full(id: &str) -> Value {
        json!({
            "id": id, "threadId": "t", "labelIds": ["INBOX"], "sizeEstimate": 400,
            "payload": {
                "mimeType": "text/plain",
                "headers": [{"name": "Content-Type", "value": "text/plain; charset=UTF-8"}],
                "body": {"size": 5, "data": "Qm9keSA"},
            },
        })
    }

    /// What is known of all mail is kept until then.
    #[tokio::test]
    async fn headers_are_in_once_the_first_sync_says_so() {
        let (_dir, ctx, config) = queued_account().await;
        let account_id = config.id;
        let is_in = async |account_id| {
            let read = ctx.db.read(move |conn| headers_in(conn, account_id));
            read.await.unwrap()
        };
        assert!(is_in(account_id).await);
        assert!(!is_in(account_id + 1).await, "no sync yet");
        let begins = ctx.db.write(|conn| {
            conn.execute("UPDATE gmail_sync_state SET backfill_done = 0", [])?;
            Ok(())
        });
        begins.await.unwrap();
        assert!(!is_in(account_id).await);
    }

    /// On a clock that runs, as the others here stand still between steps.
    #[tokio::test]
    async fn a_minute_with_room_is_not_waited_for() {
        let pace = crate::sync::pacing::Pace::default().account(1);
        pace.spend(cost::BACKGROUND_MINUTE / 2);
        let found = tokio::time::timeout(Duration::from_secs(5), room(&pace, GROUP));
        assert_eq!(found.await, Ok(GROUP));
    }

    #[tokio::test]
    async fn the_walk_stores_bodies_inbox_first_and_counts_their_quota() {
        let (_dir, ctx, config) = queued_account().await;
        let (origin, requests) = stand_in_answering(|(_, target, _)| {
            let id = target
                .trim_start_matches("/gmail/v1/users/me/messages/")
                .split('?')
                .next()
                .unwrap()
                .to_owned();
            (200, "application/json".into(), full(&id).to_string())
        })
        .await;
        let mut events = ctx.bus.subscribe();
        let (_settings_tx, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        let walk = tokio::spawn({
            let (ctx, config) = (ctx.clone(), config.clone());
            let base = format!("{origin}/gmail/v1/users/me");
            async move { run_at(ctx, config, settings_rx, nudges, &base).await }
        });
        nudge.send(()).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(CoreEvent::MailUpdated { .. }) = events.recv().await {
                    return;
                }
            }
        })
        .await;
        walk.abort();
        assert!(stored.is_ok(), "no body was stored");
        let mut targets: Vec<String> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|(_, target, _)| target.clone())
            .collect();
        // They were asked for together.
        targets.sort_unstable_by(|one, other| other.cmp(one));
        assert_eq!(
            targets,
            [
                "/gmail/v1/users/me/messages/m3?format=full",
                "/gmail/v1/users/me/messages/m2?format=full",
                "/gmail/v1/users/me/messages/m1?format=full",
            ]
        );
        let states: Vec<(i64, String)> = ctx
            .db
            .read(|conn| {
                let mut stmt = conn.prepare("SELECT id, body_state FROM messages ORDER BY id")?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        let kept: Vec<i64> = states
            .iter()
            .filter(|(_, state)| state == "cached")
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(kept, [1, 2, 3, 4]);
        // Three whole messages: 180 units in this minute.
        let pace = ctx.pace.account(config.id);
        let share = cost::BACKGROUND_MINUTE;
        assert!(pace.room_at(share - 180, share) <= Instant::now());
        assert!(pace.room_at(share - 179, share) > Instant::now());
    }

    #[tokio::test]
    async fn with_none_left_it_waits_for_new_mail_or_the_next_try() {
        let (_dir, ctx, _config) = queued_account().await;
        let mut writes = ctx.db.writes();
        let soon = Duration::from_secs(10);
        let waiting = Duration::from_millis(100);
        let rests = more_to_download(&mut writes, None);
        assert!(tokio::time::timeout(waiting, rests).await.is_err());

        // The next try of a body that failed, and none that has passed.
        let now = now_ms();
        let retry_at = ctx
            .db
            .write(move |conn| {
                for (message, at) in [(1, now - 1), (2, now + 60_000), (3, now + 300)] {
                    conn.execute(
                        "INSERT INTO sync_failures (account_id, stage, message_id, next_retry_at,
                                                    last_error, created_at, updated_at)
                         VALUES (1, 'content', ?1, ?2, 'refused', 0, 0)",
                        rusqlite::params![message, at],
                    )?;
                }
                repo::messages::next_content_retry(conn, 1, now)
            })
            .await
            .unwrap();
        assert_eq!(retry_at, Some(now + 300));
        // That write may bring a body to download.
        let written = more_to_download(&mut writes, None);
        tokio::time::timeout(soon, written).await.unwrap();
        let retry = more_to_download(&mut writes, retry_at);
        tokio::time::timeout(soon, retry).await.unwrap();
        assert!(now_ms() >= now + 300);
    }

    #[tokio::test]
    async fn gmail_asking_to_wait_pauses_the_account() {
        let (_dir, ctx, config) = queued_account().await;
        let (origin, requests) = stand_in_answering(|_| {
            (
                429,
                "application/json".into(),
                json!({"error": {"code": 429, "message": "Too many requests",
                                 "errors": [{"reason": "rateLimitExceeded"}]}})
                .to_string(),
            )
        })
        .await;
        let (_settings_tx, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        let walk = tokio::spawn({
            let (ctx, config) = (ctx.clone(), config.clone());
            let base = format!("{origin}/gmail/v1/users/me");
            async move { run_at(ctx, config, settings_rx, nudges, &base).await }
        });
        nudge.send(()).await.unwrap();
        let pace = ctx.pace.account(config.id);
        let paused = tokio::time::timeout(Duration::from_secs(10), async {
            while pace.paused().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        // Nothing more goes out while Gmail's wait lasts.
        tokio::time::sleep(Duration::from_millis(300)).await;
        walk.abort();
        assert!(paused.is_ok(), "the account didn't pause");
        assert_eq!(requests.lock().unwrap().len(), 3);
    }

    /// As many bodies as `room` says, for `minutes`, while the account's other
    /// requests spend `others` units every five seconds. Returns how many came
    /// when.
    async fn groups(others: u32, minutes: u64) -> Vec<(Duration, usize)> {
        let pace = crate::sync::pacing::Pace::default().account(1);
        let began = Instant::now();
        let ends = began + Duration::from_secs(60 * minutes);
        let spend = {
            let pace = Arc::clone(&pace);
            async move {
                while Instant::now() < ends {
                    pace.spend(others);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        };
        let walk = async {
            let mut groups = Vec::new();
            while Instant::now() < ends {
                let fits = room(&pace, GROUP).await;
                groups.push((began.elapsed(), fits));
                for _ in 0..fits {
                    pace.spend(cost::MESSAGES_GET_CONTENT);
                }
                // In no minute more than there is for it.
                let share = cost::BACKGROUND_MINUTE;
                assert!(pace.room_at(0, share) <= Instant::now());
                tokio::time::sleep(SPACING * fits as u32).await;
            }
            groups
        };
        tokio::join!(walk, spend).0
    }

    #[tokio::test(start_paused = true)]
    async fn three_groups_come_in_a_minute() {
        let came = groups(0, 10).await;
        assert!(came.iter().all(|(_, bodies)| *bodies == GROUP), "{came:?}");
        assert!((30..=31).contains(&came.len()), "{came:?}");
    }

    /// 1,620 units a minute go to other requests, so a group never has room.
    #[tokio::test(start_paused = true)]
    async fn beside_many_other_requests_fewer_bodies_come() {
        let mut came = groups(135, 10).await;
        // They have it at the start.
        came.retain(|(at, _)| at.as_secs() > 120);
        assert!(came.iter().all(|(_, bodies)| *bodies < GROUP), "{came:?}");
        let bodies: usize = came.iter().map(|(_, bodies)| bodies).sum();
        assert!(bodies >= 20, "{came:?}");
        // With no room at all, none comes.
        let came = groups(cost::BACKGROUND_MINUTE / 10, 10).await;
        assert!(came.len() <= 3, "{came:?}");
    }

    /// Fourteen messages: eleven come three at a time and are stored
    /// together, the others later. One that is opened doesn't wait for them.
    #[tokio::test]
    async fn a_group_comes_three_at_a_time_and_is_stored_together() {
        let (_dir, ctx, config) = queued_account().await;
        ctx.db
            .write(|conn| {
                for id in 11..22 {
                    conn.execute(
                        "INSERT INTO messages (id, account_id, thread_id, folder_id, subject,
                                               from_addr, date, body_state, gm_msgid, size)
                         VALUES (?1, 1, 1, 1, 's', 'a@mail.example', 1000 + ?1, 'none',
                                 'm' || ?1, 400)",
                        [id],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        // The three newest get their answers once all of them were asked for.
        let first = Arc::new(tokio::sync::Barrier::new(3));
        let (origin, requests) = stand_in_holding(
            |(_, target, _)| {
                let id = target.trim_start_matches("/gmail/v1/users/me/messages/");
                let id = id.split('?').next().unwrap();
                (200, "application/json".into(), full(id).to_string())
            },
            move |target| {
                let newest = ["/m21?", "/m20?", "/m19?"];
                let is_one = newest.iter().any(|id| target.contains(id));
                is_one.then(|| Arc::clone(&first))
            },
        )
        .await;
        let mut events = ctx.bus.subscribe();
        let (_settings_tx, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        let base = format!("{origin}/gmail/v1/users/me");
        let walk = tokio::spawn({
            let (ctx, config, base) = (ctx.clone(), config.clone(), base.clone());
            async move { run_at(ctx, config, settings_rx, nudges, &base).await }
        });
        nudge.send(()).await.unwrap();
        let mut updates = 0;
        let here = async |what: &'static str| {
            let count = ctx.db.read(move |conn| {
                let sql = format!("SELECT COUNT(*) FROM messages WHERE body_state = '{what}'");
                Ok(conn.query_row(&sql, [], |row| row.get::<_, i64>(0))?)
            });
            count.await.unwrap()
        };
        let stored = async {
            while updates == 0 {
                let event = events.recv().await.unwrap();
                updates += usize::from(matches!(event, CoreEvent::MailUpdated { .. }));
            }
        };
        tokio::time::timeout(Duration::from_secs(30), stored)
            .await
            .expect("the first group came");
        // One was here before.
        assert_eq!(here("cached").await, 1 + GROUP as i64);
        assert_eq!(requests.lock().unwrap().len(), GROUP);

        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let opened = GmailQueued {
            message_id: 1,
            gm_msgid: "m1".into(),
            size: 400,
        };
        let open = fetch(&ctx, &config, &api, &base, opened);
        let (opened, body) = tokio::time::timeout(Duration::from_secs(10), open)
            .await
            .expect("it waits for no group");
        let body = vec![(opened.gm_msgid, body.unwrap())];
        store_hydrated_bodies(&ctx, &config, body).await.unwrap();
        assert_eq!(here("cached").await, 2 + GROUP as i64);
        assert_eq!(requests.lock().unwrap().len(), GROUP + 1);
        walk.abort();
    }

    #[tokio::test]
    async fn a_message_gmail_no_longer_has_waits_and_the_walk_goes_on() {
        let (_dir, ctx, config) = queued_account().await;
        let (origin, _requests) = stand_in_answering(|(_, target, _)| {
            if target.contains("/m3?") {
                return (
                    404,
                    "application/json".into(),
                    json!({"error": {"code": 404, "message": "Requested entity was not found."}})
                        .to_string(),
                );
            }
            let id = target
                .trim_start_matches("/gmail/v1/users/me/messages/")
                .split('?')
                .next()
                .unwrap()
                .to_owned();
            (200, "application/json".into(), full(&id).to_string())
        })
        .await;
        let mut events = ctx.bus.subscribe();
        let (_settings_tx, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        let walk = tokio::spawn({
            let (ctx, config) = (ctx.clone(), config.clone());
            let base = format!("{origin}/gmail/v1/users/me");
            async move { run_at(ctx, config, settings_rx, nudges, &base).await }
        });
        nudge.send(()).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(CoreEvent::MailUpdated { .. }) = events.recv().await {
                    return;
                }
            }
        })
        .await;
        assert!(stored.is_ok());
        // It is noted right after the others are stored.
        let noted = async {
            let count = "SELECT COUNT(*) FROM sync_failures WHERE message_id = 3";
            while ctx
                .db
                .read(move |conn| Ok(conn.query_row(count, [], |row| row.get::<_, i64>(0))?))
                .await
                .unwrap()
                == 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), noted)
            .await
            .expect("the failure is noted");
        walk.abort();
        let (retry_at, kept): (Option<i64>, i64) = ctx
            .db
            .read(|conn| {
                let retry_at = conn.query_row(
                    "SELECT next_retry_at FROM sync_failures
                     WHERE stage = 'content' AND message_id = 3",
                    [],
                    |row| row.get(0),
                )?;
                let kept = conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE body_state = 'cached' AND id IN (1, 2)",
                    [],
                    |row| row.get(0),
                )?;
                Ok((retry_at, kept))
            })
            .await
            .unwrap();
        assert!(retry_at.is_some_and(|at| at > now_ms()));
        assert_eq!(kept, 2);
    }

    #[tokio::test]
    async fn headers_only_downloads_nothing() {
        let (_dir, ctx, mut config) = queued_account().await;
        config.settings.download = DownloadPolicy::Headers;
        let requests = Arc::new(Mutex::new(0));
        let (origin, _) = stand_in_answering({
            let requests = Arc::clone(&requests);
            move |_| {
                *requests.lock().unwrap() += 1;
                (200, "application/json".into(), "{}".into())
            }
        })
        .await;
        let (_settings_tx, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        let walk = tokio::spawn({
            let (ctx, config) = (ctx.clone(), config.clone());
            let base = format!("{origin}/gmail/v1/users/me");
            async move { run_at(ctx, config, settings_rx, nudges, &base).await }
        });
        nudge.send(()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        walk.abort();
        assert_eq!(*requests.lock().unwrap(), 0);
    }
}
