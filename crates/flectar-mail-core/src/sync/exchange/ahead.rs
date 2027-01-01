//! Message texts that come ahead of time (#253).
use super::*;
use crate::sync::engine::reserve_background_body_bytes;
use futures::stream::{FuturesUnordered, StreamExt};
use std::time::Duration;
use tokio::time::Instant;

/// Bodies that come ahead of time. Each is a request of its own, but they
/// are stored together, because a transaction for each writes the same
/// pages of the database and its search index again every time.
#[derive(Default)]
pub(super) struct Ahead {
    waiting: VecDeque<repo::ews::QueuedBody>,
    fetched: Vec<FetchedBody>,
    bytes: usize,
    since: Option<Instant>,
    /// Messages larger than [`Self::SHARE`], which come with none beside them.
    large: HashSet<i64>,
    /// Until then they come one by one, as the line is too slow for more.
    slow_until: Option<Instant>,
    pub(super) asked: Asked,
}

/// What to do about the next body.
enum Next {
    /// It downloads now, beside others if `together`.
    Start(repo::ews::QueuedBody, bool),
    /// It has to wait until another is here, or none is left.
    Nothing,
    /// The server gets no more requests before then.
    Pause(Instant),
}

impl Ahead {
    /// Graph answers four requests of an app for a mailbox at a time. One
    /// stays free for what somebody opens and for the account's checks.
    pub(super) const PLACES: usize = 3;
    /// The most bytes of each of them, which together take no more memory
    /// than one large message does.
    pub(super) const SHARE: i64 = 5 * 1024 * 1024;
    const LISTED: i64 = 100;
    const SLOW: Duration = Duration::from_secs(10 * 60);
    /// The most bodies, bytes and time that wait to be stored.
    const MOST: usize = 20;
    const BYTES: usize = 1024 * 1024;
    const TIME: Duration = Duration::from_secs(2);

    fn keep(&mut self, body: FetchedBody) {
        self.bytes += body.bytes;
        self.since.get_or_insert_with(Instant::now);
        self.fetched.push(body);
    }

    fn is_due(&self) -> bool {
        self.fetched.len() >= Self::MOST
            || self.bytes >= Self::BYTES
            || self
                .since
                .is_some_and(|since| since.elapsed() >= Self::TIME)
    }

    async fn store(&mut self, ctx: &SyncCtx, config: &AccountConfig) -> Result<()> {
        if self.fetched.is_empty() {
            return Ok(());
        }
        ctx.db.bulk_turn().await;
        self.bytes = 0;
        self.since = None;
        let thread_ids = store_fetched(ctx, config, std::mem::take(&mut self.fetched)).await?;
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        Ok(())
    }

    async fn next(
        &mut self,
        ctx: &SyncCtx,
        config: &AccountConfig,
        client: &Mailbox,
        running: &Running,
    ) -> Result<Next> {
        if config.settings.download == DownloadPolicy::Headers || ctx.metered.downloads_wait() {
            return Ok(Next::Nothing);
        }
        let is_graph = matches!(client, Mailbox::Graph(_));
        let is_slow = self.slow_until.is_some_and(|until| until > Instant::now());
        let places = if is_graph && !is_slow {
            Self::PLACES
        } else {
            1
        };
        if running.count >= places || running.alone {
            return Ok(Next::Nothing);
        }
        if self.waiting.is_empty() {
            // The list has what is under way or isn't stored yet, too.
            if running.count > 0 {
                return Ok(Next::Nothing);
            }
            self.store(ctx, config).await?;
            self.waiting = bodies_to_come(ctx, config).await?.into();
        }
        let Some(next) = self.waiting.front() else {
            return Ok(Next::Nothing);
        };
        let together =
            places > 1 && next.size <= Self::SHARE && !self.large.contains(&next.message_id);
        if !together && running.count > 0 {
            return Ok(Next::Nothing);
        }
        if is_graph {
            if let Some(free) = self.asked.full_until() {
                return Ok(Next::Pause(free));
            }
            self.asked.count();
        }
        let next = self.waiting.pop_front();
        Ok(next.map_or(Next::Nothing, |next| Next::Start(next, together)))
    }
}

/// The downloads under way.
#[derive(Default)]
struct Running {
    count: usize,
    /// The one there is has the line and the memory to itself.
    alone: bool,
    /// There were several since there last was none.
    crowded: bool,
}

/// The texts that the server was asked for lately, by the minute. Graph
/// takes 10,000 requests of an app for a mailbox in ten minutes, and the rest
/// of them are for everything else.
#[derive(Default)]
pub(super) struct Asked {
    minutes: VecDeque<(Instant, usize)>,
}

impl Asked {
    pub(super) const MOST: usize = 7_500;
    const MINUTE: Duration = Duration::from_secs(60);
    /// A minute counts until its last request is ten minutes old.
    const KEPT: Duration = Duration::from_secs(11 * 60);

    pub(super) fn count(&mut self) {
        let now = Instant::now();
        match self.minutes.back_mut() {
            Some((start, count)) if now < *start + Self::MINUTE => *count += 1,
            _ => self.minutes.push_back((now, 1)),
        }
    }

    /// When the next request may go out, unless it may now.
    fn full_until(&mut self) -> Option<Instant> {
        let now = Instant::now();
        while let Some((start, _)) = self.minutes.front()
            && *start + Self::KEPT <= now
        {
            self.minutes.pop_front();
        }
        let asked: usize = self.minutes.iter().map(|(_, count)| count).sum();
        let (start, _) = self.minutes.front()?;
        (asked >= Self::MOST).then(|| *start + Self::KEPT)
    }
}

/// Downloads the bodies that wait to come ahead of time, when the account's
/// settings want bodies and the connection isn't metered, until `wake` has
/// something else to do. No other starts then, but those under way still
/// come. Returns what `wake` did, or None when nothing is left to download,
/// and the error that ended it. What came is stored either way.
pub(super) async fn download_ahead<W>(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    ahead: &mut Ahead,
    wake: impl Future<Output = W>,
) -> (Option<W>, Result<()>) {
    let mut wake = std::pin::pin!(wake);
    let mut woken = wake.as_mut().now_or_never();
    let mut failed = None;
    let mut downloads = FuturesUnordered::new();
    let mut running = Running::default();
    // Held once there is more than is stored together, but not while the
    // server gets no requests.
    let mut bulk_writes = None;
    loop {
        let mut pause = None;
        while woken.is_none() && failed.is_none() {
            match ahead.next(ctx, config, client, &running).await {
                Ok(Next::Start(body, together)) => {
                    downloads.push(fetch_ahead(ctx, config, client, body, together));
                    running.count += 1;
                    running.alone = !together;
                    running.crowded |= running.count > 1;
                    if ahead.waiting.len() >= Ahead::MOST {
                        bulk_writes.get_or_insert_with(|| ctx.db.bulk_writes());
                    }
                }
                Ok(Next::Nothing) => break,
                Ok(Next::Pause(until)) => {
                    pause = Some(until);
                    break;
                }
                Err(error) => failed = Some(error),
            }
        }
        if downloads.is_empty() {
            if pause.is_none() || woken.is_some() || failed.is_some() {
                break;
            }
            if let Err(error) = ahead.store(ctx, config).await {
                failed = Some(error);
                break;
            }
            bulk_writes = None;
        }
        let free = async {
            match pause {
                Some(until) => tokio::time::sleep_until(until).await,
                None => std::future::pending().await,
            }
        };
        let (body, together, fetched) = tokio::select! {
            biased;
            why = &mut wake, if woken.is_none() => {
                woken = Some(why);
                continue;
            }
            Some(download) = downloads.next() => download,
            () = free => continue,
        };
        let crowded = running.crowded;
        running.count -= 1;
        if running.count == 0 {
            running = Running::default();
        }
        let done = match fetched {
            Ok(fetched) => {
                if let Some(fetched) = fetched {
                    ahead.keep(fetched);
                }
                Ok(())
            }
            Err(CoreError::ResponseTooLarge { .. }) if together => {
                ahead.large.insert(body.message_id);
                ahead.waiting.push_front(body);
                Ok(())
            }
            // It had only a part of the line.
            Err(CoreError::Offline) if crowded => {
                ahead.slow_until = Some(Instant::now() + Ahead::SLOW);
                ahead.waiting.push_front(body);
                Ok(())
            }
            // Something about this message: it waits as a body that failed
            // does, and comes when it's opened.
            Err(error) if about_the_message(&error) => {
                let message_id = body.message_id;
                tracing::warn!(account_id = config.id, message_id, %error, "Exchange: a body didn't download");
                record_content_failure_details(ctx, vec![(message_id, error.to_string())])
                    .await
                    .map(drop)
            }
            Err(error) => Err(error),
        };
        let stored = if ahead.is_due() {
            ahead.store(ctx, config).await
        } else {
            Ok(())
        };
        for error in [done, stored].into_iter().filter_map(Result::err) {
            // The time the server asked to wait counts most.
            if failed.is_none() || matches!(error, CoreError::RateLimited { .. }) {
                failed = Some(error);
            }
        }
    }
    drop(downloads);
    // The next time begins with what is newest then.
    ahead.waiting.clear();
    let stored = ahead.store(ctx, config).await;
    drop(bulk_writes);
    (woken, failed.map_or(stored, Err))
}

async fn fetch_ahead(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    body: repo::ews::QueuedBody,
    together: bool,
) -> (repo::ews::QueuedBody, bool, Result<Option<FetchedBody>>) {
    let most = if together {
        Ahead::SHARE
    } else {
        LARGEST_AHEAD
    };
    // Graph does not include MIME size in message deltas.
    let budget = if body.size <= 0 { most } else { body.size };
    let _memory = reserve_background_body_bytes(budget as u64).await;
    let fetched = download_body(
        ctx,
        config,
        client,
        body.message_id,
        BodyFetch::Background,
        most,
    )
    .await;
    (body, together, fetched)
}

/// The next bodies that wait to come ahead of time.
async fn bodies_to_come(
    ctx: &SyncCtx,
    config: &AccountConfig,
) -> Result<Vec<repo::ews::QueuedBody>> {
    let queue = body_queue(config, Ahead::LISTED);
    ctx.db.read(move |conn| queue(conn)).await
}

/// Whether the account's settings want bodies and none is left to download, or
/// none downloads now.
pub(super) fn none_to_come(
    ctx: &SyncCtx,
    config: &AccountConfig,
) -> impl FnOnce(&rusqlite::Connection) -> Result<bool> + Send + 'static {
    let wanted =
        config.settings.download != DownloadPolicy::Headers && !ctx.metered.downloads_wait();
    let queue = wanted.then(|| body_queue(config, 1));
    move |conn| match queue {
        Some(queue) => Ok(queue(conn)?.is_empty()),
        None => Ok(true),
    }
}

fn body_queue(
    config: &AccountConfig,
    limit: i64,
) -> impl FnOnce(&rusqlite::Connection) -> Result<Vec<repo::ews::QueuedBody>> + Send + 'static {
    let account_id = config.id;
    let since = config.settings.mail_history.cutoff_ms_at(now_ms());
    let unsynced = config.settings.unsynced_folders.clone();
    // Graph's $value is a complete MIME message. Leave messages with
    // attachments on the server unless the user chose to download both.
    let include_attachments = config.mail_protocol != MailProtocol::Graph
        || config.settings.download == DownloadPolicy::Everything;
    move |conn| {
        let left_out = repo::folders::left_out(conn, account_id, &unsynced)?
            .into_iter()
            .map(|folder| folder.id)
            .collect::<Vec<_>>();
        repo::ews::body_download_queue(
            conn,
            account_id,
            since,
            LARGEST_AHEAD,
            limit,
            &left_out,
            include_attachments,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn texts_leave_the_server_room_for_other_requests() {
        let mut asked = Asked::default();
        let began = Instant::now();
        for n in 0..Asked::MOST {
            assert_eq!(asked.full_until(), None, "{n}");
            asked.count();
            if n == Asked::MOST / 2 {
                tokio::time::advance(Asked::MINUTE * 5).await;
            }
        }
        assert_eq!(asked.full_until(), Some(began + Asked::KEPT));
        tokio::time::advance(Asked::MINUTE * 6).await;
        assert_eq!(asked.full_until(), None);
        for _ in 0..=Asked::MOST / 2 {
            asked.count();
        }
        // Those of the second half still count.
        let free = began + Asked::MINUTE * 5 + Asked::KEPT;
        assert_eq!(asked.full_until(), Some(free));
    }
}
