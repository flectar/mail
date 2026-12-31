//! Sends that go out beside the account's other work (#1704). A first sync, a
//! large message or a long queue of changes can take many minutes, and a
//! message somebody sends goes out meanwhile, over the same connection.
//!
//! A pass reads mail before it stores it. When a send ended in between, what
//! the pass read is from before: it would show the sent message as a draft
//! again, or, at the end of a full sync, take it away. So [`Sends`] keeps
//! which sends ended since, the pass leaves their messages alone, and the
//! next one, which follows at once, reads them again.

use super::{execute_claimed, read_again};
use crate::db::repo;
use crate::error::{CoreError, LimitKind, Result};
use crate::jmap::client::ConnectedClient;
use crate::models::{AccountConfig, now_ms};
use crate::sync::engine::{SyncCtx, until_next_send};
use jmap_client::email::Email;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// How soon a send is looked at again that waits for another change to its
/// draft.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The sends that ended while the account's worker runs. After a restart the
/// server is asked for everything that changed since the last pass, so none
/// of this is stored.
#[derive(Debug, Default)]
pub(crate) struct Sends(Mutex<Ended>);

#[derive(Debug, Default)]
struct Ended {
    /// How many sends ended.
    count: u64,
    /// The messages they were for, each with the count after its last one.
    messages: HashMap<i64, u64>,
    /// The Emails that a pass left alone, and the next one reads again.
    left: HashSet<String>,
    /// The last pass ended without a checkpoint.
    again: bool,
}

impl Sends {
    fn lock(&self) -> MutexGuard<'_, Ended> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What [`Self::under_way`] takes to tell of the sends that end from now
    /// on. The clock isn't asked, as it can jump.
    pub(super) fn so_far(&self) -> u64 {
        self.lock().count
    }

    /// A send of the message ended, however it went. It has to be noted before
    /// its action is, so that one of the two always tells of it. A send that
    /// the server or this device now holds until its time is noted as waiting
    /// first, and waiting keeps its message by itself (see
    /// [`repo::actions::has_pending_remote_creation`]).
    pub(super) fn ended(&self, message_id: i64) {
        let mut ended = self.lock();
        ended.count += 1;
        let count = ended.count;
        ended.messages.insert(message_id, count);
    }

    /// The messages of the account with a send under way, or with one that
    /// ended after `since`.
    pub(super) fn under_way(
        &self,
        conn: &Connection,
        account_id: i64,
        since: u64,
    ) -> Result<HashSet<i64>> {
        let mut messages = repo::actions::being_sent(conn, account_id)?;
        let ended = self.lock();
        let later = ended.messages.iter().filter(|(_, count)| **count > since);
        messages.extend(later.map(|(id, _)| *id));
        Ok(messages)
    }

    /// A pass left these Emails alone.
    pub(super) fn leave(&self, emails: Vec<String>) {
        self.lock().left.extend(emails);
    }

    /// A pass ended without a checkpoint, so the next one follows at once.
    pub(super) fn pass_again(&self) {
        self.lock().again = true;
    }

    /// As [`Self::leaves_some`], which tells of it once.
    pub(super) fn left_some(&self) -> bool {
        let ended = self.lock();
        ended.again || !ended.left.is_empty()
    }

    /// Whether the last pass left something to the next: Emails that none has
    /// read again yet, or, told once, its checkpoint.
    fn leaves_some(&self) -> bool {
        let mut ended = self.lock();
        std::mem::take(&mut ended.again) || !ended.left.is_empty()
    }
}

/// Emails as the server had them.
pub(super) struct Page {
    pub(super) emails: Vec<Email>,
    /// The sends that had ended when they were asked for (see
    /// [`Sends::so_far`]). None for what a change to a draft read for itself.
    pub(super) asked: Option<u64>,
}

impl From<Vec<Email>> for Page {
    fn from(emails: Vec<Email>) -> Self {
        Self {
            emails,
            asked: None,
        }
    }
}

/// Reads the Emails again that the last pass left alone.
pub(super) async fn read_left(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<()> {
    let left = Vec::from_iter(std::mem::take(&mut ctx.jmap_sends.lock().left));
    if left.is_empty() {
        return Ok(());
    }
    let read = read_again(ctx, config, c, &left, None).await;
    if read.is_err() {
        ctx.jmap_sends.leave(left);
    }
    read
}

/// How the sends beside some work went.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Went {
    /// At least one went out, or was tried.
    any: bool,
    /// More are due.
    more: bool,
}

impl Went {
    /// Whether another pass has something to do at once: more sends, the
    /// changes that waited for one, or what the last pass left to it.
    pub(super) async fn leaves_work(&self, ctx: &SyncCtx, account_id: i64) -> Result<bool> {
        if ctx.jmap_sends.leaves_some() || self.more {
            return Ok(true);
        }
        if !self.any {
            return Ok(false);
        }
        ctx.db
            .read(move |conn| repo::actions::has_due_except_send(conn, account_id, now_ms()))
            .await
    }
}

/// Does `work`, and carries out the account's sends beside it as they come
/// due, one at a time. `wake` tells of a new one. A send under way is
/// finished, whatever becomes of `work`, and what is due when `work` is done
/// goes out then, for as long as new mail can wait.
///
/// Both are polled all the time, as either can hold what the other waits for:
/// the renewal of a sign-in, a lock, or a place in the database's queue.
pub(super) async fn beside<T>(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    wake: &mut mpsc::Receiver<()>,
    work: impl Future<Output = Result<T>>,
) -> Result<(T, Went)> {
    let (tell, over) = oneshot::channel();
    let work = async move {
        let done = work.await;
        let _ = tell.send(done.is_ok());
        done
    };
    let (done, went) = if takes_two_requests(c) {
        tokio::join!(work, go_out(ctx, config, c, wake, over))
    } else {
        (work.await, go_out(ctx, config, c, wake, over).await)
    };
    match (done, went) {
        // The account waits as a whole from here on, for as long as the server
        // said. The work isn't dropped before, as nobody would carry out the
        // changes that it has claimed. It ends when it is refused itself, or
        // is done.
        (_, Err(error @ CoreError::RateLimited { .. })) => Err(error),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(done), Ok(went)) => Ok((done, went)),
    }
}

/// Whether the server takes a request while it answers another one (RFC 8620
/// section 2, `maxConcurrentRequests`).
fn takes_two_requests(c: &ConnectedClient) -> bool {
    let session = c.client.session();
    session
        .core_capabilities()
        .is_none_or(|core| core.max_concurrent_requests() > 1)
}

/// The sends of [`beside`], until `over` tells that the work ended, and
/// whether it went well.
async fn go_out(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    wake: &mut mpsc::Receiver<()>,
    mut over: oneshot::Receiver<bool>,
) -> Result<Went> {
    let account_id = config.id;
    let mut went = Went::default();
    // The server took no request beside the work's.
    let mut refused = false;
    // Once the work is done, until when more may start.
    let mut ends: Option<Instant> = None;
    loop {
        if ends.is_none() {
            let ok = if refused {
                Some((&mut over).await.unwrap_or(false))
            } else {
                match over.try_recv() {
                    Ok(ok) => Some(ok),
                    Err(oneshot::error::TryRecvError::Closed) => Some(false),
                    Err(oneshot::error::TryRecvError::Empty) => None,
                }
            };
            match ok {
                Some(true) => ends = Some(Instant::now() + crate::queue::MAX_SLICE_DURATION),
                // The next pass sends what is left.
                Some(false) => return Ok(went),
                None => {}
            }
        }
        // The query covers every wake-up that came so far.
        while wake.try_recv().is_ok() {}
        let claimed = ctx
            .db
            .write(move |conn| repo::actions::claim_independent_send(conn, account_id, now_ms()))
            .await?;
        if let Some(action) = claimed {
            went.any = true;
            match execute_claimed(ctx, config, c, action, ends.is_none()).await {
                // It waits as it did, and goes out once the work is done.
                Err(CoreError::RateLimited {
                    kind: LimitKind::Connections,
                    ..
                }) if ends.is_none() => {
                    refused = true;
                    continue;
                }
                sent => sent?,
            }
            if ends.is_some_and(|ends| Instant::now() >= ends) {
                went.more = ctx
                    .db
                    .read(move |conn| repo::actions::has_due_sends(conn, account_id, now_ms()))
                    .await?;
                return Ok(went);
            }
            continue;
        }
        if ends.is_some() {
            return Ok(went);
        }
        let ok = tokio::select! {
            ok = &mut over => ok,
            open = until_next_send(ctx, account_id, wake, LOOK_AGAIN) => {
                if open {
                    continue;
                }
                // Nothing tells of new sends any more, as the account stops.
                (&mut over).await
            }
        };
        if !ok.unwrap_or(false) {
            return Ok(went);
        }
        ends = Some(Instant::now() + crate::queue::MAX_SLICE_DURATION);
    }
}

/// Whether the Email is of a message that `sending` has: linked to it, or a
/// version of its draft, which has its Message-ID.
pub(super) fn is_of(
    conn: &Connection,
    sending: &HashSet<i64>,
    linked: Option<i64>,
    draft: Option<&str>,
) -> Result<bool> {
    if let Some(id) = linked {
        return Ok(sending.contains(&id));
    }
    let Some(message_id) = draft else {
        return Ok(false);
    };
    for id in sending {
        let same = conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM messages WHERE id=?1 AND message_id=?2)")?
            .query_row(params![id, message_id], |row| row.get(0))?;
        if same {
            return Ok(true);
        }
    }
    Ok(false)
}
