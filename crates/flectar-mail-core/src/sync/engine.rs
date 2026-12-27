//! Per-account sync actors. The main actor's IMAP connection runs a cycle
//! loop of only the cheap, latency-sensitive work: drain commands -> execute
//! due IMAP actions -> per-folder new-mail checks and flag/expunge
//! reconciliation. Everything heavy runs on its own connections in parallel:
//! first-time header backfills and historical extension on the dedicated
//! history connection (`run_history_backfill`), and bulk body downloads on a
//! pool of up to BODY_POOL_CONNS connections (`run_backfill_pool`). SMTP
//! submission also has a dedicated durable worker, so sending never waits for
//! a mailbox cycle. Cycles
//! therefore finish in seconds and the actor is back in IDLE almost
//! immediately, so new mail keeps arriving fast even during a huge backfill.
//!
//! Each cycle first asks the server for every folder's STATUS, in one
//! LIST-STATUS command where offered, and opens only the folders whose counts
//! changed since they were last synced; every fifth cycle still opens them
//! all, since STATUS does not report stars or labels. A folder the server
//! refuses to open is skipped on the same connection, and the folder list is
//! read again, so one renamed or deleted on the server goes away.
//!
//! On servers that support it the actor waits in IMAP IDLE between cycles, so
//! new inbox mail wakes it within seconds; the user-selected periodic cycle is
//! still a correctness backstop. Servers without IDLE use that same cadence. Either
//! way commands (body fetches, action nudges) interrupt the wait immediately
//! because it selects on the command channel.

use super::body_failures::{self, BodyFailure};
use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::config::Paths;
use crate::db::Db;
use crate::db::repo::{self, folders::Folder};
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus, SyncProgress};
use crate::imap::{self, FetchedFlags, FetchedHeader, ImapCredentials, Session, Traffic};
use crate::models::*;
use crate::oauth::tokens::TokenProvider;
use crate::queue;
use crate::waiting::large_step;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use tokio::sync::{RwLock, mpsc, oneshot, watch};

use super::fetched_attachment::FetchedAttachment;
use super::pacing::{self, BulkPermit, Pause};
use super::rest::Rest;

const HEADER_CHUNK: usize = 200;
/// How many UIDs a check asks for the headers of without a SEARCH for those
/// that exist. A gap among them costs nothing, but the headers of mail marked
/// as deleted come along.
const UNSEARCHED_MOST: u32 = 50;
/// How many messages that are gone from the server one job of the store
/// removes. What the user does goes in between (#2202).
const GONE_CHUNK: usize = 200;
/// How many times in all new Inbox mail the scan left to the failure ledger
/// may fail before a check leaves it to the history worker, so a message the
/// server can't send doesn't keep closing the connection new mail comes on.
const LIVE_HEADER_TRIES: i64 = 3;
/// The most of that mail a check fetches again, one FETCH each, before it
/// goes on. The rest comes in a follow-up straight after, as with queued
/// actions.
const LIVE_HEADER_RETRIES: usize = 20;
/// Priority reads stay small so opening one thread never monopolizes the
/// dedicated reader connection.
const PRIORITY_BODY_FETCH_CHUNK: usize = 25;
/// Background selective reads are grouped into one multi-UID FETCH whenever
/// their MIME section layouts match. A large UID batch removes the per-message
/// network round trip and permits hundreds of small messages per second on a
/// fast server.
const BODY_FETCH_CHUNK: usize = 200;
/// Of how many new messages in a folder a check brings the texts too. The
/// texts of more, and of large ones, come over the pool's connections, so
/// that the account's own stays free for what comes next.
const NEW_TEXTS_MOST: usize = 10;
/// How large those texts are together at most, by their BODYSTRUCTURE.
const NEW_TEXTS_BYTES: u64 = 256 * 1024;
/// How much of them one command asks for. Nothing else can go over the
/// connection until that is here, on a slow line too.
const NEW_TEXTS_PART: u64 = 64 * 1024;
/// How large a text that has a command to itself can be. Newsletters stay just
/// below 102 KB, where Gmail cuts them off.
const NEW_TEXT_ALONE: u64 = 128 * 1024;
/// How long a check goes on asking for them.
const NEW_TEXTS_TIME: std::time::Duration = std::time::Duration::from_secs(2);
/// Each round queues at most this many missing IDs across the account,
/// regardless of mailbox size. Older rows are reached through keyset pages.
const BODY_PLAN_PAGE: i64 = 2 * BODY_FETCH_CHUNK as i64;
/// At most two account rounds may retain a 400-ID planning page and its
/// workers at once. Release after each round so waiting accounts can advance.
/// This is acquired before the shared body-byte permit; foreground reads use
/// neither permit.
const BACKGROUND_BODY_PLAN_PAGES: usize = 2;
static BACKGROUND_BODY_PLAN_BUDGET: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();

fn background_plan_pages() -> std::sync::Arc<tokio::sync::Semaphore> {
    BACKGROUND_BODY_PLAN_BUDGET
        .get_or_init(|| {
            std::sync::Arc::new(tokio::sync::Semaphore::new(BACKGROUND_BODY_PLAN_PAGES))
        })
        .clone()
}

async fn reserve_background_plan_page() -> tokio::sync::OwnedSemaphorePermit {
    background_plan_pages()
        .acquire_owned()
        .await
        .expect("body planning budget is never closed")
}

/// Bound one selective response independently of message count. Two workers at
/// this ceiling use modest memory while still allowing high-throughput bursts.
const MAX_SELECTIVE_BATCH_BYTES: u64 = 8 * 1024 * 1024;
const MAX_MICROSOFT_BATCH_BYTES: u64 = 4 * 1024 * 1024;
/// Concurrent IMAP connections dedicated to bulk body backfill. Together with
/// the sync actor and the on-demand reader that's BODY_POOL_CONNS + 2
/// connections per account, well under common server caps (Gmail allows 15).
const BODY_POOL_CONNS: usize = 2;
const HISTORY_CHUNK: u32 = 500;
/// From how many headers, and from how many texts, a connection has them
/// compressed where the server offers it. Both are about 512 KB: a header with
/// its flags takes 1 KB, and the texts of usual mail and newsletters together
/// 16 KB each.
const HEADERS_WORTH_PACKING: i64 = 500;
const TEXTS_WORTH_PACKING: usize = 32;
/// How long the folder list stays current before LIST reads it again, as in
/// K-9 Mail (Geary: 15 minutes). A folder the server refuses to open has it
/// read at once.
const FOLDER_LIST_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// How often every folder is compared with the server although the numbers
/// say that nothing changed in it, for a server that counts wrongly.
const COMPARE_ALL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
/// Short retry used only while a new account does not have an Inbox row yet.
const IDLE_FALLBACK_SECS: u64 = 20;
/// A change made in the app has every folder checked after it, unless one was
/// this long ago at most. Then the next check comes once it was this long ago.
const CHECKED_LATELY: std::time::Duration = std::time::Duration::from_secs(60);
/// An account at rest shows a check once it has run this long. Most are over
/// before, and each change of what it shows wakes three threads.
const CHECK_SHOWS_AFTER: std::time::Duration = std::time::Duration::from_millis(300);
/// A connection that waited this long between checks is tried with NOOP
/// before a check uses it.
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// Checks further apart than this close the connection between them.
const KEEP_OPEN_MOST: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Re-issue IDLE at least this often (RFC 2177 recommends < 29 min) to keep the
/// connection alive through NAT/firewall idle timeouts.
const IDLE_MAX: std::time::Duration = std::time::Duration::from_secs(25 * 60);
const FLAG_WINDOW: i64 = 1000; // most recent N UIDs get flag reconciliation
/// The most changed messages that are read, and stored in one job, at a time.
const FLAG_BATCH: usize = 2000;
const SYNC_COMMAND_QUEUE_CAPACITY: usize = 64;
const PRIORITY_FETCH_QUEUE_CAPACITY: usize = 128;
/// One sync answers every request waiting, so a few are plenty.
const CONTACT_REQUEST_QUEUE_CAPACITY: usize = 8;

#[derive(Debug, Clone, Copy)]
struct InboxBaseline {
    uid_validity: Option<i64>,
    /// UIDs below this value existed at the first successful INBOX SELECT and
    /// are launch catch-up. UIDs at/above it arrived while Flectar Mail was running.
    first_live_uid: u32,
    /// Whether to look for removed mail once the scan for new mail caught up,
    /// until that went through.
    removals_due: bool,
    /// How many messages the server had in it as its last sync ended. Unknown
    /// once the app moved mail after that.
    messages: Option<u32>,
}

impl InboxBaseline {
    /// Of an Inbox whose newest message now is `high`.
    fn above(high: u32, uid_validity: Option<i64>) -> Self {
        Self {
            uid_validity,
            first_live_uid: high.saturating_add(1).max(1),
            removals_due: false,
            messages: None,
        }
    }
}

#[derive(Debug, Clone)]
struct CycleMode {
    /// When the cycle started, from before it read the account's settings.
    started: i64,
    /// Cycles completed so far; every fifth checks every folder in full.
    cycle: u64,
    foreground_only: bool,
    immediate_follow_up: bool,
    /// Whether one LIST reports every folder's STATUS on this connection.
    list_status: bool,
    /// What the server pushed for the Inbox during IDLE since the last cycle.
    inbox_pushed: PushedChanges,
    folders: FolderSync,
}

/// What a cycle needs from the store before it asks the server anything.
struct CycleStart {
    folders: Vec<Folder>,
    known: HashMap<i64, repo::folders::ServerStatus>,
    /// Whether changes made here wait for the server.
    changes_due: bool,
}

impl CycleStart {
    fn read(conn: &Connection, account_id: i64) -> Result<Self> {
        Ok(Self {
            folders: repo::folders::list(conn, Some(account_id))?,
            known: repo::folders::server_statuses(conn, account_id)?,
            changes_due: queue::any_due(conn, account_id)?,
        })
    }
}

/// How a cycle ended.
struct CycleEnd {
    /// More is left, for a cycle straight away.
    more: bool,
    /// What the wait needs, of a cycle that already brought the account to
    /// rest.
    rest: Option<AtRest>,
}

impl CycleEnd {
    fn more(more: bool) -> Self {
        Self { more, rest: None }
    }
}

/// What the wait after a cycle needs from the store.
struct AtRest {
    /// The app's interval between checks.
    app_interval: std::time::Duration,
    /// Whether older mail waits for its text.
    text_waits: bool,
    inbox: Option<Folder>,
}

impl AtRest {
    fn read(conn: &Connection, account_id: i64) -> Result<Self> {
        let cutoff = repo::accounts::get_config(conn, account_id)?
            .and_then(|config| config.settings.mail_history.cutoff_ms_at(now_ms()));
        Ok(Self {
            app_interval: stored_sync_interval(conn)?,
            text_waits: repo::messages::text_waits_since(conn, account_id, cutoff)?,
            inbox: repo::folders::by_role(conn, account_id, roles::INBOX)?,
        })
    }

    /// For a store that can't be read.
    fn unknown() -> Self {
        Self {
            app_interval: sync_interval(5),
            text_waits: false,
            inbox: None,
        }
    }
}

/// Which folders a cycle syncs besides the Inbox (#253).
#[derive(Debug, Clone, Default)]
struct FolderSync {
    /// The folders this device leaves out of its background sync, by path.
    unsynced: std::collections::BTreeSet<String>,
    /// Folders opened since the last cycle, which it checks in full though
    /// they're left out.
    checks: HashSet<i64>,
}

impl FolderSync {
    /// Whether the cycle syncs `folder`.
    fn includes(&self, folder: &Folder) -> bool {
        repo::folders::syncs(folder, &self.unsynced) || self.checks.contains(&folder.id)
    }
}

/// Changes the server reported for the selected Inbox during IDLE. The next
/// cycle checks for them at once instead of at its next full pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PushedChanges {
    /// New mail came, so the cycle begins with the Inbox.
    arrivals: bool,
    /// The Inbox as it is still open since the wait, if all that happened to
    /// it is that new mail came.
    open: Option<OpenInbox>,
    flags: bool,
    removals: bool,
}

/// An Inbox that stayed open while new mail came to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenInbox {
    messages: u32,
    /// How many of them came since it was opened.
    came: u32,
}

impl PushedChanges {
    fn add(&mut self, change: imap::MailboxChange) {
        match change {
            imap::MailboxChange::Flags => self.flags = true,
            imap::MailboxChange::Removal => self.removals = true,
            imap::MailboxChange::Arrival => {}
        }
    }

    fn add_all(&mut self, unasked: &imap::Unasked) {
        self.arrivals |= unasked.came > 0;
        self.flags |= unasked.flags;
        self.removals |= unasked.removals;
    }
}

/// How the Inbox stood when it wasn't as its last sync left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Difference {
    /// The newest message the sync hasn't seen, or 0 if there is none.
    newest: u32,
    /// How many messages the server has in it.
    messages: u32,
}

#[derive(Debug)]
pub enum SyncCmd {
    SyncNow {
        complete: Option<oneshot::Sender<std::result::Result<(), String>>>,
    },
    FetchBody {
        message_id: i64,
    },
    RunActions,
    /// The device's network came back, or this account couldn't reach its
    /// server and something about the network changed: the account checks
    /// its connection and looks for mail. Neither ends a wait the server
    /// named, nor does it try a refused sign-in again.
    NetworkBack,
    Shutdown,
}

#[derive(Clone)]
pub struct AccountHandle {
    pub account_id: i64,
    tx: mpsc::Sender<SyncCmd>,
    /// Separate channel + connection for on-demand body reads so opening a
    /// message never waits behind a long bulk-sync cycle on the main actor.
    body_tx: mpsc::Sender<PriorityFetchCmd>,
    /// Wake the SMTP or Exchange worker, or let Gmail check for sends
    /// during a draft upload, and JMAP during a sync. One wake-up covers all
    /// due sends.
    send_tx: Option<mpsc::Sender<()>>,
    /// Set for accounts whose mail exists only on this device (POP3), where a
    /// message's original file can only be downloaded again from the server.
    restore_tx: Option<mpsc::Sender<RestoreRequest>>,
    /// Unset for local mail, which has no settings.
    settings_tx: Option<watch::Sender<crate::models::AccountSettings>>,
    /// The account's server timeout (#252), which limits how long an
    /// attachment is waited for. Unset where the account's worker ends a
    /// download by itself when the server is silent, see [`ends_by_itself`].
    attachment_timeout: Option<std::time::Duration>,
    /// See [`Self::attachments_at_once`].
    attachments_at_once: usize,
    /// IMAP, JMAP and Exchange accounts: folders opened that the account's
    /// sync leaves out, which its next pass checks (#253).
    folder_checks: Option<FolderChecks>,
    /// JMAP accounts, whose worker syncs their contacts: requests to sync
    /// them now.
    contacts_tx: Option<mpsc::Sender<oneshot::Sender<()>>>,
    /// The account's tasks, shared by the handle's clones. [`Self::stop`]
    /// takes them to wait for them to end.
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

/// Folders an IMAP, JMAP or Exchange account's worker checks in its next
/// pass (#253).
pub(crate) type FolderChecks = Arc<std::sync::Mutex<HashSet<i64>>>;

/// A request to download a stored message's original file again after it
/// went missing from this device. Answered with the file's new path.
pub(crate) struct RestoreRequest {
    pub message_id: i64,
    pub complete: oneshot::Sender<std::result::Result<String, String>>,
}

/// Restoring waits for any running download session to end first.
const RESTORE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

#[derive(Debug)]
pub(crate) enum PriorityFetchCmd {
    Body(i64),
    Attachment {
        attachment_id: i64,
        complete: oneshot::Sender<std::result::Result<FetchedAttachment, String>>,
    },
    /// Search the account's server past the mail kept here.
    Search {
        tree: crate::search::Expr,
        cursor: ServerSearchCursor,
        limit: usize,
        complete: oneshot::Sender<std::result::Result<ServerHits, String>>,
    },
}

/// What a message downloads for, which says how long it may take.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyFetch {
    /// Somebody opened it, or a rule reads it. It comes for as long as its
    /// data does (#1701).
    Open,
    /// As `Open`, and also when it's cached, as its file disappeared.
    Refresh,
    /// Ahead of time. The account's sync waits for it, so it ends after the
    /// server timeout, however much of it came.
    Background,
}

/// What a server search of one account found: its messages, kept here as
/// their headers, newest first, and where the search goes on from unless it
/// found all there is.
#[derive(Debug)]
pub(crate) struct ServerHits {
    pub message_ids: Vec<i64>,
    pub next: Option<ServerSearchCursor>,
}

/// How long a server search may take, a slow server's whole folder list
/// included.
const SERVER_SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// How many pages of a server's results one page of a server search goes
/// through for mail not kept here, when the newest are kept here already.
pub(crate) const SERVER_SEARCH_PAGES: usize = 20;

impl AccountHandle {
    /// Have the account's sends that are due go out, where another worker
    /// than its sync makes them. Whether one runs.
    pub(crate) fn wake_sender(&self) -> bool {
        self.send_tx
            .as_ref()
            .is_some_and(|tx| match tx.try_send(()) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(())) => true,
                Err(mpsc::error::TrySendError::Closed(())) => false,
            })
    }

    pub fn send(&self, cmd: SyncCmd) -> bool {
        let wakes_sender = matches!(&cmd, SyncCmd::RunActions | SyncCmd::NetworkBack);
        let sender_woken = wakes_sender && self.wake_sender();
        // Route priority body fetches to the dedicated reader connection;
        // everything else drives the bulk sync actor.
        let primary_woken = match cmd {
            SyncCmd::FetchBody { message_id } => self
                .body_tx
                .try_send(PriorityFetchCmd::Body(message_id))
                .is_ok(),
            other => match self.tx.try_send(other) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(command)) => {
                    if let SyncCmd::SyncNow {
                        complete: Some(complete),
                    } = command
                    {
                        let _ = complete.send(Err("sync command queue is busy".into()));
                    }
                    false
                }
                Err(mpsc::error::TrySendError::Closed(command)) => {
                    if let SyncCmd::SyncNow {
                        complete: Some(complete),
                    } = command
                    {
                        let _ = complete.send(Err("sync worker stopped".into()));
                    }
                    false
                }
            },
        };
        primary_woken || sender_woken
    }

    /// The queue of requests to the worker that reads for the user.
    pub(crate) fn reads(&self) -> mpsc::Sender<PriorityFetchCmd> {
        self.body_tx.clone()
    }

    /// Stop every worker owned by this account immediately. This is used when
    /// credentials or the remote account identity change, so an old in-flight
    /// worker cannot commit data from the previous server after replacement.
    pub fn abort(&self) {
        let _ = self.tx.try_send(SyncCmd::Shutdown);
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            task.abort();
        }
    }

    /// As [`Self::abort`], and return once every task has ended. Aborting
    /// only cancels a task at its next await, so until then it may still
    /// queue a database write. Once this returns none can, and the writes it
    /// queued run before any queued after (the database has one writer).
    pub async fn stop(&self) {
        self.abort();
        let tasks = std::mem::take(
            &mut *self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for task in tasks {
            let _ = task.await;
        }
    }

    /// Check a folder this device leaves out of its sync, once, as it's
    /// opened (#253). Whether the account's worker was told.
    pub fn check_folder(&self, folder_id: i64) -> bool {
        let Some(checks) = &self.folder_checks else {
            return false;
        };
        checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(folder_id);
        self.send(SyncCmd::SyncNow { complete: None })
    }

    pub fn sync_now(&self) -> oneshot::Receiver<std::result::Result<(), String>> {
        let (tx, rx) = oneshot::channel();
        self.send(SyncCmd::SyncNow { complete: Some(tx) });
        rx
    }

    /// Sync the account's contacts now, when its worker syncs them. The
    /// answer comes once a sync that started after this call finished, or
    /// couldn't. `None` when there is nothing to wait for.
    pub fn sync_contacts(&self) -> Option<oneshot::Receiver<()>> {
        let (tx, rx) = oneshot::channel();
        // A full queue holds requests that a sync still to come answers.
        self.contacts_tx.as_ref()?.try_send(tx).ok()?;
        Some(rx)
    }

    pub fn update_settings(&self, settings: crate::models::AccountSettings) {
        if let Some(settings_tx) = &self.settings_tx {
            settings_tx.send_replace(settings);
            self.send(SyncCmd::SyncNow { complete: None });
        }
    }

    /// Download a stored message's original again; see [`RestoreRequest`].
    pub(crate) async fn restore_message(&self, message_id: i64) -> Result<String> {
        let restore_tx = self.restore_tx.as_ref().ok_or_else(|| {
            CoreError::Other("this account reads its messages from the server".into())
        })?;
        let (tx, rx) = oneshot::channel();
        restore_tx
            .send(RestoreRequest {
                message_id,
                complete: tx,
            })
            .await
            .map_err(|_| CoreError::Other("mail worker stopped".into()))?;
        tokio::time::timeout(RESTORE_TIMEOUT, rx)
            .await
            .map_err(|_| CoreError::Other("downloading the message again timed out".into()))?
            .map_err(|_| CoreError::Other("mail worker stopped".into()))?
            .map_err(CoreError::Other)
    }

    /// Searches the account's server for `tree` from `cursor`: the newest
    /// `limit` messages it finds, kept here as their headers.
    pub(crate) async fn search_server(
        &self,
        tree: crate::search::Expr,
        cursor: ServerSearchCursor,
        limit: usize,
    ) -> Result<ServerHits> {
        let (tx, rx) = oneshot::channel();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.body_tx.send(PriorityFetchCmd::Search {
                tree,
                cursor,
                limit,
                complete: tx,
            }),
        )
        .await
        .map_err(|_| CoreError::Other("the mail reader is busy".into()))?
        .map_err(|_| CoreError::Other("the mail reader stopped".into()))?;
        tokio::time::timeout(SERVER_SEARCH_TIMEOUT, rx)
            .await
            .map_err(|_| CoreError::Network("the server took too long to search".into()))?
            .map_err(|_| CoreError::Other("the mail reader stopped".into()))?
            .map_err(CoreError::Other)
    }

    /// How many attachments this is asked for before the first came.
    pub(crate) fn attachments_at_once(&self) -> usize {
        self.attachments_at_once
    }

    /// The file of attachment `attachment_id`, from a message of
    /// `message_size` bytes, all of which may have to come for it. It's
    /// waited for as long as its data comes, or on IMAP and Gmail, whose
    /// workers don't tell, as long as a message of that size may take.
    pub(crate) async fn fetch_attachment(
        &self,
        attachment_id: i64,
        message_size: Option<i64>,
    ) -> Result<FetchedAttachment> {
        let (tx, rx) = oneshot::channel();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.body_tx.send(PriorityFetchCmd::Attachment {
                attachment_id,
                complete: tx,
            }),
        )
        .await
        .map_err(|_| CoreError::Other("attachment reader queue is busy".into()))?
        .map_err(|_| CoreError::Other("attachment reader stopped".into()))?;
        let answer = match self.attachment_timeout {
            Some(timeout) => {
                let least = imap::ATTACHMENT_TIMEOUT;
                let size = message_size.map_or(0, |size| size.max(0) as u64);
                let wait = crate::net::timeouts::for_size(least, size);
                let wait = crate::net::timeouts::stretch(wait, timeout);
                tokio::time::timeout(wait + std::time::Duration::from_secs(10), rx)
                    .await
                    .map_err(|_| CoreError::Imap("attachment request timed out".into()))?
            }
            None => rx.await,
        };
        answer
            .map_err(|_| CoreError::Other("attachment reader stopped".into()))?
            .map_err(CoreError::Other)
    }
}

#[cfg(test)]
impl AccountHandle {
    /// A handle whose commands go to `tx`, with no worker behind it.
    pub(crate) fn for_test(account_id: i64, tx: mpsc::Sender<SyncCmd>) -> Self {
        let (body_tx, _) = mpsc::channel(1);
        Self {
            account_id,
            tx,
            body_tx,
            send_tx: None,
            restore_tx: None,
            settings_tx: None,
            attachment_timeout: Some(crate::net::timeouts::STANDARD),
            attachments_at_once: ATTACHMENTS_AHEAD,
            folder_checks: Some(FolderChecks::default()),
            contacts_tx: None,
            tasks: Default::default(),
        }
    }

    /// A handle with no worker behind it, and what the worker would hear of
    /// its settings.
    pub(crate) fn for_test_settings(
        account_id: i64,
        settings: AccountSettings,
    ) -> (Self, watch::Receiver<AccountSettings>) {
        let (settings_tx, settings_rx) = watch::channel(settings);
        let handle = Self {
            settings_tx: Some(settings_tx),
            ..Self::for_test(account_id, mpsc::channel(1).0)
        };
        (handle, settings_rx)
    }

    /// [`Self::for_test`], whose wake-ups of the sends go to `send_tx`.
    pub(crate) fn for_test_sends(
        account_id: i64,
        tx: mpsc::Sender<SyncCmd>,
        send_tx: mpsc::Sender<()>,
    ) -> Self {
        Self {
            send_tx: Some(send_tx),
            ..Self::for_test(account_id, tx)
        }
    }

    /// A handle whose body requests go to `body_tx`, with `task` as its
    /// worker.
    pub(crate) fn for_test_bodies(
        account_id: i64,
        body_tx: mpsc::Sender<PriorityFetchCmd>,
        task: tokio::task::JoinHandle<()>,
    ) -> Self {
        let (tx, _) = mpsc::channel(1);
        Self {
            body_tx,
            tasks: Arc::new(std::sync::Mutex::new(vec![task])),
            ..Self::for_test(account_id, tx)
        }
    }

    /// A handle whose commands go to `tx` and whose body requests go to
    /// `body_tx`, with `reader` as the worker that takes those.
    pub(crate) fn for_test_workers(
        account_id: i64,
        tx: mpsc::Sender<SyncCmd>,
        body_tx: mpsc::Sender<PriorityFetchCmd>,
        reader: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            tx,
            ..Self::for_test_bodies(account_id, body_tx, reader)
        }
    }

    /// Whether `other` is a handle of this same worker.
    pub(crate) fn same_worker(&self, other: &AccountHandle) -> bool {
        self.tx.same_channel(&other.tx)
    }
}

#[cfg(test)]
mod account_handle_tests {
    use super::*;

    #[tokio::test]
    async fn action_nudge_wakes_sync_and_smtp_workers() {
        let (tx, mut rx) = mpsc::channel(1);
        let (body_tx, _body_rx) = mpsc::channel(1);
        let (send_tx, mut send_rx) = mpsc::channel(1);
        let (settings_tx, _settings_rx) = watch::channel(crate::db::testutil::account_settings());
        let handle = AccountHandle {
            account_id: 7,
            tx,
            body_tx,
            send_tx: Some(send_tx),
            restore_tx: None,
            settings_tx: Some(settings_tx),
            attachment_timeout: Some(crate::net::timeouts::STANDARD),
            attachments_at_once: ATTACHMENTS_AHEAD,
            folder_checks: None,
            contacts_tx: None,
            tasks: Default::default(),
        };

        assert!(handle.send(SyncCmd::RunActions));
        assert!(matches!(rx.recv().await, Some(SyncCmd::RunActions)));
        assert_eq!(send_rx.recv().await, Some(()));
    }

    /// An attachment that takes an hour still comes where the worker ends by
    /// itself when the server is silent. Elsewhere it has the time its
    /// message's size takes (#1701).
    #[tokio::test(start_paused = true)]
    async fn issue_1701_an_attachment_is_waited_for_while_its_data_comes() {
        use std::time::Duration;
        let hour = Duration::from_secs(60 * 60);
        for (protocol, limited) in [
            (MailProtocol::Jmap, false),
            (MailProtocol::Exchange, false),
            (MailProtocol::Graph, false),
            (MailProtocol::Imap, true),
            (MailProtocol::Gmail, true),
        ] {
            let (body_tx, mut body_rx) = mpsc::channel(1);
            let worker = tokio::spawn(async move {
                while let Some(PriorityFetchCmd::Attachment { complete, .. }) = body_rx.recv().await
                {
                    tokio::time::sleep(hour).await;
                    let _ = complete.send(Ok(b"plan".to_vec().into()));
                }
            });
            let mut handle = AccountHandle::for_test_bodies(7, body_tx, worker);
            handle.attachment_timeout =
                (!ends_by_itself(protocol)).then_some(crate::net::timeouts::STANDARD);
            let started = tokio::time::Instant::now();
            let fetched = handle.fetch_attachment(1, Some(16 * 1024 * 1024)).await;
            if limited {
                assert!(fetched.is_err(), "{protocol:?}");
                // 256 seconds for 16 MiB, and 10 more.
                assert_eq!(started.elapsed(), Duration::from_secs(266), "{protocol:?}");
            } else {
                assert_eq!(fetched.unwrap().into_bytes(), b"plan", "{protocol:?}");
                assert_eq!(started.elapsed(), hour, "{protocol:?}");
            }
        }
    }
}

#[derive(Clone)]
pub struct SyncCtx {
    pub db: Db,
    pub calendar_db: Db,
    pub bus: EventBus,
    pub paths: Arc<Paths>,
    pub tokens: TokenProvider,
    pub credentials: CredentialStoreHandle,
    /// When each account's server asked to be left alone until, and how
    /// many connections it takes (#251).
    pub pace: Arc<super::pacing::Pace>,
    /// Whether downloading ahead of time waits on a metered connection
    /// (#253).
    pub metered: Arc<crate::net::metered::Metered>,
    /// The accounts' calendar tasks: a JMAP account's worker starts one for
    /// the calendars its server offers, and passes their pushes on to it.
    pub calendars: crate::caldav::task::CalTasks,
    /// The bodies the reader asked for that couldn't be downloaded (#1116).
    pub body_failures: Arc<super::body_failures::BodyFailures>,
    /// The push connections of JMAP sign-ins, one for each.
    pub(crate) push_hubs: Arc<crate::jmap::push::PushHubs>,
    /// From when a complete sync of each account counts for agents (#1025).
    pub(crate) sync_baseline: Arc<crate::agents::sync::SyncBaseline>,
    /// The accounts' workers.
    pub(crate) workers: Weak<RwLock<HashMap<i64, AccountHandle>>>,
    /// The drafts that a composer or an agent's call has open.
    pub(crate) open_drafts: Arc<crate::open_drafts::OpenDrafts>,
    /// The sends that ended while a JMAP account's worker runs. Each worker
    /// starts with its own.
    pub(crate) jmap_sends: Arc<crate::jmap::sync::Sends>,
    /// The newest mail of folders that a worker looked through for a message.
    /// Each worker starts with its own.
    pub(crate) newest_mail: Arc<crate::queue::NewestMail>,
}

impl SyncCtx {
    /// Has the account's worker go by `settings` from now on.
    pub(crate) async fn tell_worker(&self, account_id: i64, settings: AccountSettings) {
        let Some(workers) = self.workers.upgrade() else {
            return;
        };
        let worker = workers.read().await.get(&account_id).cloned();
        if let Some(worker) = worker {
            worker.update_settings(settings);
        }
    }

    /// Has the account's worker send the changes that wait for the server.
    pub(crate) async fn run_actions(&self, account_id: i64) {
        let Some(workers) = self.workers.upgrade() else {
            return;
        };
        let worker = workers.read().await.get(&account_id).cloned();
        if let Some(worker) = worker {
            worker.send(SyncCmd::RunActions);
        }
    }
}

#[cfg(test)]
impl SyncCtx {
    /// A context over the stores a test made, with no OAuth sign-in waiting
    /// and a network that isn't metered.
    pub(crate) fn for_tests(
        db: Db,
        calendar_db: Db,
        paths: Arc<Paths>,
        credentials: CredentialStoreHandle,
    ) -> Self {
        let bus = EventBus::new();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let calendars = crate::caldav::task::CalTasks::new(
            calendar_db.clone(),
            db.clone(),
            bus.clone(),
            tokens.clone(),
            credentials.clone(),
        );
        Self {
            db,
            calendar_db,
            bus,
            paths,
            tokens,
            credentials,
            pace: Default::default(),
            metered: Default::default(),
            calendars,
            body_failures: Default::default(),
            push_hubs: Default::default(),
            sync_baseline: Arc::new(crate::agents::sync::SyncBaseline::new()),
            workers: Default::default(),
            open_drafts: Default::default(),
            jmap_sends: Default::default(),
            newest_mail: Default::default(),
        }
    }
}

/// Whether the worker that opens the mail of a `protocol` account ends a
/// download when the server is silent, and only then (#1701).
fn ends_by_itself(protocol: MailProtocol) -> bool {
    match protocol {
        MailProtocol::Jmap | MailProtocol::Exchange | MailProtocol::Graph => true,
        MailProtocol::Gmail | MailProtocol::Imap | MailProtocol::Pop3 | MailProtocol::Local => {
            false
        }
    }
}

pub fn spawn_account(ctx: SyncCtx, config: AccountConfig) -> AccountHandle {
    let account_id = config.id;
    // Mail on this device connects nowhere.
    if config.mail_protocol != MailProtocol::Local {
        ctx.pace.starting(account_id);
    }
    let (tx, rx) = mpsc::channel(SYNC_COMMAND_QUEUE_CAPACITY);
    let (body_tx, body_rx) = mpsc::channel(PRIORITY_FETCH_QUEUE_CAPACITY);
    let (settings_tx, settings_rx) = watch::channel(config.settings.clone());
    // Every task of the account waits for its servers as long as its server
    // timeout says (#252).
    let server_timeout = config.settings.connection.server_timeout();
    let attachment_timeout = (!ends_by_itself(config.mail_protocol)).then_some(server_timeout);
    // Only IMAP's reader asks for several at once, and has a mail that is
    // opened go before those that wait.
    let attachments_at_once = match config.mail_protocol {
        MailProtocol::Imap => ATTACHMENTS_AHEAD,
        _ => 1,
    };
    let folder_checks = matches!(
        config.mail_protocol,
        MailProtocol::Imap | MailProtocol::Jmap | MailProtocol::Exchange | MailProtocol::Graph
    )
    .then(FolderChecks::default);
    // A JMAP account's worker syncs its contacts too.
    let (contacts_tx, contacts_rx) = mpsc::channel(CONTACT_REQUEST_QUEUE_CAPACITY);
    let contacts_tx = (config.mail_protocol == MailProtocol::Jmap).then_some(contacts_tx);
    // Gmail and JMAP send from their own worker, Gmail also during an upload
    // and JMAP during a sync. SMTP-based protocols and Exchange get a
    // dedicated submission worker that never waits behind mailbox sync.
    let (joins, send_tx, restore_tx) =
        crate::net::timeouts::sync_scope(server_timeout, || match config.mail_protocol {
            MailProtocol::Gmail => {
                // Rules can run there as Gmail filters.
                let rules = crate::net::timeouts::spawn_with(|| {
                    crate::server_rules::watch(ctx.clone(), config.clone())
                });
                let (send_tx, send_rx) = mpsc::channel(1);
                let mut joins =
                    crate::sync::gmail::spawn(ctx, config, rx, body_rx, settings_rx, send_rx);
                joins.push(rules);
                (joins, Some(send_tx), None)
            }
            MailProtocol::Jmap => {
                let (send_tx, send_rx) = mpsc::channel(1);
                let joins = crate::jmap::sync::spawn(
                    ctx,
                    config,
                    rx,
                    body_rx,
                    settings_rx,
                    folder_checks.clone().unwrap_or_default(),
                    (contacts_rx, send_rx),
                );
                (joins, Some(send_tx), None)
            }
            MailProtocol::Imap => {
                let (send_tx, send_rx) = mpsc::channel(1);
                // These carry idempotent wakeups rather than work. A single
                // pending item represents every newer nudge and prevents bursts
                // from retaining memory.
                let (pool_tx, pool_rx) = mpsc::channel(1);
                let (hist_tx, hist_rx) = mpsc::channel(1);
                let mut joins = vec![
                    crate::net::timeouts::spawn_with(|| {
                        run_send_dispatcher(ctx.clone(), config.clone(), send_rx, tx.clone())
                    }),
                    crate::net::timeouts::spawn_with(|| {
                        showing_checks(
                            ctx.clone(),
                            account_id,
                            run_actor(
                                ctx.clone(),
                                config.clone(),
                                rx,
                                pool_tx.clone(),
                                hist_tx,
                                settings_rx.clone(),
                                folder_checks.clone().unwrap_or_default(),
                            ),
                        )
                    }),
                    crate::net::timeouts::spawn_with(|| {
                        run_body_fetcher(ctx.clone(), config.clone(), body_rx)
                    }),
                    crate::net::timeouts::spawn_with(|| {
                        run_backfill_pool(ctx.clone(), config.clone(), pool_rx, settings_rx.clone())
                    }),
                    crate::net::timeouts::spawn_with(|| {
                        run_history_backfill(
                            ctx.clone(),
                            config.clone(),
                            hist_rx,
                            pool_tx,
                            settings_rx,
                        )
                    }),
                ];
                // Other IMAP servers may keep automatic replies and rules in
                // a Sieve script. Microsoft keeps replies in the mailbox
                // settings, and rules as inbox rules.
                if config.provider == Provider::Generic {
                    joins.push(crate::net::timeouts::spawn_with(|| {
                        crate::sieve::watch(ctx, config)
                    }));
                } else if config.provider == Provider::Microsoft {
                    joins.push(crate::net::timeouts::spawn_with(|| {
                        crate::server_rules::watch(ctx, config)
                    }));
                }
                (joins, Some(send_tx), None)
            }
            MailProtocol::Pop3 => {
                let (send_tx, send_rx) = mpsc::channel(1);
                let (restore_tx, restore_rx) = mpsc::channel(PRIORITY_FETCH_QUEUE_CAPACITY);
                let joins = vec![
                    crate::net::timeouts::spawn_with(|| {
                        run_send_dispatcher(ctx.clone(), config.clone(), send_rx, tx.clone())
                    }),
                    crate::net::timeouts::spawn_with(|| {
                        showing_checks(
                            ctx.clone(),
                            account_id,
                            crate::sync::pop3::run(
                                ctx,
                                config,
                                crate::sync::pop3::Inputs {
                                    commands: rx,
                                    reads: body_rx,
                                    restores: restore_rx,
                                    settings: settings_rx,
                                },
                            ),
                        )
                    }),
                ];
                (joins, Some(send_tx), Some(restore_tx))
            }
            MailProtocol::Local => (
                vec![crate::tasks::spawn_with(|| {
                    crate::sync::local::run(ctx, account_id, rx, body_rx)
                })],
                None,
                None,
            ),
            // Its sends go out through a submission worker of their own, as
            // SMTP ones do, so they never wait behind the mailbox's sync.
            MailProtocol::Exchange | MailProtocol::Graph => {
                let (send_tx, send_rx) = mpsc::channel(1);
                let mut joins = vec![crate::net::timeouts::spawn_with(|| {
                    run_send_dispatcher(ctx.clone(), config.clone(), send_rx, tx.clone())
                })];
                if config.mail_protocol == MailProtocol::Graph {
                    joins.push(crate::net::timeouts::spawn_with(|| {
                        crate::server_rules::watch(ctx.clone(), config.clone())
                    }));
                }
                joins.extend(crate::sync::exchange::spawn(
                    ctx,
                    config,
                    rx,
                    body_rx,
                    settings_rx,
                    folder_checks.clone().unwrap_or_default(),
                    send_tx.downgrade(),
                ));
                (joins, Some(send_tx), None)
            }
        });
    AccountHandle {
        account_id,
        tx,
        body_tx,
        send_tx,
        restore_tx,
        settings_tx: Some(settings_tx),
        attachment_timeout,
        attachments_at_once,
        folder_checks,
        contacts_tx,
        tasks: Arc::new(std::sync::Mutex::new(joins)),
    }
}

/// The worker for local mail, which has no [`AccountConfig`].
pub fn spawn_local(ctx: SyncCtx, account_id: i64) -> AccountHandle {
    let (tx, rx) = mpsc::channel(SYNC_COMMAND_QUEUE_CAPACITY);
    let (body_tx, body_rx) = mpsc::channel(PRIORITY_FETCH_QUEUE_CAPACITY);
    let join = crate::tasks::spawn_with(|| crate::sync::local::run(ctx, account_id, rx, body_rx));
    AccountHandle {
        account_id,
        tx,
        body_tx,
        send_tx: None,
        restore_tx: None,
        settings_tx: None,
        attachment_timeout: Some(crate::net::timeouts::STANDARD),
        attachments_at_once: 1,
        folder_checks: None,
        contacts_tx: None,
        tasks: Arc::new(std::sync::Mutex::new(vec![join])),
    }
}

/// Durable per-account SMTP dispatcher. It checks the database on startup and
/// owns its own due-time timer, so delivery does not depend on a best-effort
/// channel notification or the global scheduler.
async fn run_send_dispatcher(
    ctx: SyncCtx,
    config: AccountConfig,
    mut wake_rx: mpsc::Receiver<()>,
    action_tx: mpsc::Sender<SyncCmd>,
) {
    let account_id = config.id;
    tracing::debug!(account_id, "SMTP dispatcher started");
    // The app may have stopped between a copy's arrival and the end of its send.
    queue::arrived::end_sends(&ctx, account_id).await;
    loop {
        match large_step(queue::execute_due_sends(&ctx, &config)).await {
            Ok(result) => {
                if result.processed != 0 {
                    // A successful submission enqueues durable Sent filing.
                    // Wake the IMAP actor immediately instead of waiting for
                    // the global scheduler's next look.
                    let _ = action_tx.try_send(SyncCmd::RunActions);
                }
                if result.due_remaining {
                    continue;
                }
            }
            Err(error) => {
                // A change to an Exchange draft may have waited for this.
                if matches!(
                    config.mail_protocol,
                    MailProtocol::Exchange | MailProtocol::Graph
                ) && ctx
                    .db
                    .read(move |conn| {
                        repo::actions::has_due_except_send(conn, account_id, now_ms())
                    })
                    .await
                    .unwrap_or(true)
                {
                    let _ = action_tx.try_send(SyncCmd::RunActions);
                }
                // The executor already persisted retry/failure state. Keep the
                // worker alive. A short floor also prevents corrupt queue data
                // or a database read failure from creating a hot retry loop.
                tracing::warn!(account_id, error = %error, "SMTP dispatcher pass failed");
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                    wake = wake_rx.recv() => if wake.is_none() { return },
                }
            }
        }

        // A newly queued action may have arrived between the pass and this
        // query. It is claimed at once then.
        if !until_next_send(&ctx, account_id, &mut wake_rx, std::time::Duration::ZERO).await {
            return;
        }
    }
}

/// Waits until the account's next send comes due, or `wake_rx` tells of a new
/// one. One that is due by now, but couldn't be claimed, is looked at again
/// after `again`. Returns false once nothing can tell of new ones any more.
/// Dropped before it is done, it loses nothing.
pub(crate) async fn until_next_send(
    ctx: &SyncCtx,
    account_id: i64,
    wake_rx: &mut mpsc::Receiver<()>,
    again: std::time::Duration,
) -> bool {
    let next_due = ctx
        .db
        .read(move |conn| repo::actions::next_send_due_at(conn, account_id, now_ms()))
        .await;
    let delay = match next_due {
        Ok(Some(due_at)) if due_at <= now_ms() => {
            if again.is_zero() {
                // Yield once for fairness.
                tokio::task::yield_now().await;
                return true;
            }
            Some(again)
        }
        Ok(Some(due_at)) => Some(std::time::Duration::from_millis(
            due_at.saturating_sub(now_ms()).max(1) as u64,
        )),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(account_id, error = %error, "could not schedule the next send");
            Some(std::time::Duration::from_secs(1))
        }
    };
    let due = async {
        match delay {
            Some(delay) => tokio::time::sleep(delay).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = due => true,
        woken = wake_rx.recv() => woken.is_some(),
    }
}

pub(crate) async fn configured_sync_interval(db: &Db) -> std::time::Duration {
    db.read(|conn| stored_sync_interval(conn))
        .await
        .unwrap_or_else(|_| sync_interval(5))
}

fn stored_sync_interval(conn: &Connection) -> Result<std::time::Duration> {
    Ok(sync_interval(
        repo::settings::get(conn)?.sync_interval_minutes,
    ))
}

/// The app's interval between checks, for `minutes` of its settings.
pub(crate) fn sync_interval(minutes: i64) -> std::time::Duration {
    let minutes = match minutes {
        1 | 5 | 15 => minutes as u64,
        _ => 5,
    };
    std::time::Duration::from_secs(minutes * 60)
}

/// Dedicated reader connection. Owns its own IMAP session and services only
/// on-demand single-message body fetches (user opened a thread). Kept separate
/// from `run_actor` so reading an email is instant even while the main actor is
/// busy with a long initial backfill. Connects lazily and reconnects on error.
async fn run_body_fetcher(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<PriorityFetchCmd>,
) {
    let account_id = config.id;
    let mut session: Option<Session> = None;
    let mut deferred = std::collections::VecDeque::new();
    let mut speed = None;
    // Not the account's turn, which can be half a minute later: people open
    // mail right after waking.
    let mut returned = ctx.pace.network_returned();
    loop {
        let command = match deferred.pop_front() {
            Some(command) => command,
            None => match rx.recv().await {
                Some(command) => command,
                None => break,
            },
        };
        // A connection from before the network came back may be dead, which
        // the reader would only see after a long wait.
        if returned.take() {
            speed = None;
            if let Some(open) = session.as_mut()
                && imap::answers(open).await.is_err()
            {
                session = None;
            }
        }
        let first = match command {
            PriorityFetchCmd::Attachment {
                attachment_id,
                complete,
            } => {
                let first = WantedAttachment {
                    id: attachment_id,
                    complete,
                    failed: false,
                };
                let mut wanted = std::collections::VecDeque::from([first]);
                while !wanted.is_empty() {
                    if session.is_none() {
                        match connect(&ctx, &config).await {
                            Ok(value) => session = Some(value),
                            Err(error) => {
                                note_limit(&ctx, account_id, &error);
                                for wanted in wanted.drain(..) {
                                    let _ = wanted.complete.send(Err(error.to_string()));
                                }
                                break;
                            }
                        }
                    }
                    let Some(open) = session.as_mut() else { break };
                    match fetch_attachments(
                        &ctx,
                        open,
                        &mut speed,
                        &mut wanted,
                        &mut rx,
                        &mut deferred,
                    )
                    .await
                    {
                        AfterAttachments::Usable => {}
                        AfterAttachments::Failed => {
                            if let Some(value) = session.take() {
                                imap::logout(value).await;
                            }
                        }
                        // A goodbye would come after all of those answers.
                        AfterAttachments::Unread => drop(session.take()),
                    }
                }
                continue;
            }
            PriorityFetchCmd::Search {
                tree,
                cursor,
                limit,
                complete,
            } => {
                let mut result = Err(CoreError::Other("the server search did not run".into()));
                for _ in 0..2 {
                    if session.is_none() {
                        match connect(&ctx, &config).await {
                            Ok(value) => session = Some(value),
                            Err(error) => {
                                note_limit(&ctx, account_id, &error);
                                result = Err(error);
                                break;
                            }
                        }
                    }
                    let Some(active_session) = session.as_mut() else {
                        break;
                    };
                    match search_server(&ctx, &config, active_session, &tree, &cursor, limit).await
                    {
                        Ok(hits) => {
                            result = Ok(hits);
                            break;
                        }
                        // The server refused the search itself: asking again won't help.
                        Err(error @ CoreError::ImapRefused(_)) => {
                            result = Err(error);
                            break;
                        }
                        Err(error) => {
                            result = Err(error);
                            if let Some(value) = session.take() {
                                imap::logout(value).await;
                            }
                        }
                    }
                }
                let _ = complete.send(result.map_err(|error| error.to_string()));
                continue;
            }
            PriorityFetchCmd::Body(first) => first,
        };
        // Take every request already queued (plus a brief window for the
        // rest of a thread's messages to land) together, so each folder is
        // selected once for all of them. Each message is still asked for by
        // itself.
        let mut ids = vec![first];
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        while let Ok(command) = rx.try_recv() {
            match command {
                PriorityFetchCmd::Body(id) if ids.len() < PRIORITY_BODY_FETCH_CHUNK => ids.push(id),
                other => deferred.push_back(other),
            }
        }
        ids.sort_unstable();
        ids.dedup();

        // Try the reused session first; if it's gone stale (servers close idle
        // connections), the fetch fails, so drop it and retry once on a fresh
        // connection. Without the retry the skeleton would hang forever: the
        // requests were already consumed from the channel, and nothing
        // re-nudges them until the user reopens the thread.
        let mut fetched = false;
        let mut failure = BodyFailure::Failed;
        for attempt in 0..2 {
            if session.is_none() {
                match connect(&ctx, &config).await {
                    Ok(s) => session = Some(s),
                    Err(e) => {
                        tracing::warn!(account_id, error = %e, "body fetcher: connect failed");
                        note_limit(&ctx, account_id, &e);
                        failure = BodyFailure::of(&e);
                        break;
                    }
                }
            }
            match fetch_bodies_batch(&ctx, &config, &mut session, &ids).await {
                Ok(()) => {
                    fetched = true;
                    break;
                }
                // Asking again at once would only count against the account.
                Err(e @ CoreError::RateLimited { .. }) => {
                    tracing::warn!(account_id, error = %e, "body fetcher: the server asked to wait");
                    note_limit(&ctx, account_id, &e);
                    drop(session.take());
                    failure = BodyFailure::of(&e);
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        account_id, attempt, error = %e,
                        "body fetcher: batch fetch failed; dropping session",
                    );
                    failure = BodyFailure::of(&e);
                    // The session may be broken; drop it so the retry (and any
                    // later request) reconnects.
                    drop(session.take());
                }
            }
        }
        if fetched {
            failure = BodyFailure::Failed;
            ids = body_failures::still_claimed(&ctx, ids).await;
            if !ids.is_empty()
                && let Err(e) = fetch_bodies_batch(&ctx, &config, &mut session, &ids).await
            {
                tracing::warn!(account_id, error = %e, "body fetcher: moved messages failed");
                note_limit(&ctx, account_id, &e);
                drop(session.take());
                failure = BodyFailure::of(&e);
            }
        }
        if !ids.is_empty() {
            // Fetch didn't land. Roll body_state back to "none" for all, so
            // the bulk backfill (which only scans body_state = 'none') can
            // pick them up, and tell the reader they failed. Opening them
            // doesn't ask again until the user does, so an offline reader
            // can't spin a fail/retry loop (#1116).
            body_failures::release_all(&ctx, account_id, ids, failure).await;
        }
    }
}

/// How many attachments the reader's connection is asked for before the first
/// of them is here, at most, so that a far server is waited for once and not
/// for each. Their answers are in memory one at a time.
const ATTACHMENTS_AHEAD: usize = 4;

/// Whether another attachment of `size` bytes is asked for while `open` bytes
/// are still to come over a line that brought `speed` bytes a second. A mail
/// that somebody opens waits for them all, so beyond one attachment that is
/// only what comes within half a second. Until a first one told the speed,
/// they are asked for one by one.
fn fits_ahead(open: u64, size: u64, speed: Option<f64>) -> bool {
    speed.is_some_and(|speed| (open + size) as f64 <= speed / 2.0)
}

/// An attachment somebody waits for.
struct WantedAttachment {
    id: i64,
    complete: oneshot::Sender<std::result::Result<FetchedAttachment, String>>,
    /// Whether it failed before. It's asked for twice.
    failed: bool,
}

impl WantedAttachment {
    /// Puts it back to be asked for again, or says that it failed.
    fn fail(mut self, error: CoreError, wanted: &mut std::collections::VecDeque<Self>) {
        if self.failed {
            let _ = self.complete.send(Err(error.to_string()));
        } else {
            self.failed = true;
            wanted.push_front(self);
        }
    }
}

/// The connection after [`fetch_attachments`].
enum AfterAttachments {
    Usable,
    /// One failed on it.
    Failed,
    /// One failed on it, and answers for others are still to come.
    Unread,
}

/// Downloads the attachments `wanted`, and those that come next in `deferred`
/// and `rx`, several at once where [`fits_ahead`] says so. A mail opened in
/// the meantime comes before those not asked for yet, which then go back to
/// `deferred`. Unless the connection is usable afterwards, `wanted` holds
/// those to ask another one for. `speed` is what the line last brought, in
/// bytes a second.
async fn fetch_attachments(
    ctx: &SyncCtx,
    session: &mut Session,
    speed: &mut Option<f64>,
    wanted: &mut std::collections::VecDeque<WantedAttachment>,
    rx: &mut mpsc::Receiver<PriorityFetchCmd>,
    deferred: &mut std::collections::VecDeque<PriorityFetchCmd>,
) -> AfterAttachments {
    let mut asked = std::collections::VecDeque::<(WantedAttachment, AskedAttachment)>::new();
    let mut selected = None;
    // Since when answers come without a pause, and how much came.
    let mut since = tokio::time::Instant::now();
    let mut came = 0;
    loop {
        while matches!(
            deferred.front(),
            None | Some(PriorityFetchCmd::Attachment { .. })
        ) {
            match deferred.pop_front().or_else(|| rx.try_recv().ok()) {
                Some(PriorityFetchCmd::Attachment {
                    attachment_id,
                    complete,
                }) => wanted.push_back(WantedAttachment {
                    id: attachment_id,
                    complete,
                    failed: false,
                }),
                Some(other) => deferred.push_front(other),
                None => break,
            }
        }
        let opened = matches!(deferred.front(), Some(PriorityFetchCmd::Body(_)));
        while !opened
            && asked.len() < ATTACHMENTS_AHEAD
            && let Some(next) = wanted.pop_front()
        {
            // Nobody waits for it any more.
            if next.complete.is_closed() {
                continue;
            }
            let idle = asked.is_empty();
            let open: u64 = asked.iter().map(|(_, answer)| answer.size).sum();
            let ahead = |size| fits_ahead(open, size, *speed);
            let ahead = (!idle).then_some(&ahead as &(dyn Fn(u64) -> bool + Sync));
            let asking = tokio::time::Instant::now();
            match ask_attachment(ctx, session, &mut selected, ahead, next.id).await {
                Ok(Some(answer)) => {
                    if idle {
                        (since, came) = (asking, 0);
                    }
                    asked.push_back((next, answer));
                }
                Err(error) if idle => {
                    next.fail(error, wanted);
                    return AfterAttachments::Failed;
                }
                // Once those underway are here.
                Ok(None) | Err(_) => {
                    wanted.push_front(next);
                    break;
                }
            }
        }
        if asked.is_empty() {
            if opened && let Some(body) = deferred.pop_front() {
                for next in wanted.drain(..).rev() {
                    deferred.push_front(PriorityFetchCmd::Attachment {
                        attachment_id: next.id,
                        complete: next.complete,
                    });
                }
                deferred.push_front(body);
            }
            return AfterAttachments::Usable;
        }
        let answers = asked.iter_mut().map(|(_, answer)| answer).collect();
        let (at, ended) = read_attachment(session, answers).await;
        let Some((done, answer)) = asked.remove(at) else {
            return AfterAttachments::Unread;
        };
        match ended.and_then(|()| answer.came()) {
            Ok((fetched, bytes)) => {
                came += bytes;
                *speed = Some(came as f64 / since.elapsed().as_secs_f64().max(0.001));
                let _ = done.complete.send(Ok(fetched));
            }
            Err(error) => {
                let unread = !asked.is_empty();
                for (next, _) in asked.into_iter().rev() {
                    wanted.push_front(next);
                }
                done.fail(error, wanted);
                return if unread {
                    AfterAttachments::Unread
                } else {
                    AfterAttachments::Failed
                };
            }
        }
    }
}

/// An attachment the server was asked for.
struct AskedAttachment {
    /// With the attachment and how many bytes came for it, once they did.
    section: imap::AskedSection<(Result<FetchedAttachment>, u64)>,
    /// The section's number, for a message about it.
    name: String,
    /// How large the server says it is.
    size: u64,
    /// Where its file goes.
    dir: std::path::PathBuf,
}

impl AskedAttachment {
    /// The attachment, and how many bytes came for it.
    fn came(self) -> Result<(FetchedAttachment, u64)> {
        let (fetched, bytes) = self
            .section
            .found
            .ok_or_else(|| CoreError::NotFound(format!("attachment section {}", self.name)))?;
        Ok((fetched?, bytes))
    }
}

/// Reads until one of `asked` is complete, and returns which one that is and
/// how it ended.
async fn read_attachment(
    session: &mut Session,
    asked: Vec<&mut AskedAttachment>,
) -> (usize, Result<()>) {
    let parts = asked.into_iter().map(|one| (&one.dir, &mut one.section));
    let (dirs, mut sections): (Vec<_>, Vec<_>) = parts.unzip();
    imap::read_asked_sections(session, &mut sections, |at, header, body| {
        let decode = || FetchedAttachment::decode(dirs[at], header, body);
        (crate::waiting::blocking(decode), body.len() as u64)
    })
    .await
}

/// Asks for attachment `attachment_id`, choosing its folder unless it's the
/// `selected` one. While others are underway, `ahead` says whether one of that
/// size is asked for as well. None is when it isn't, or when choosing the
/// folder or finding the attachment takes a question of its own.
async fn ask_attachment(
    ctx: &SyncCtx,
    session: &mut Session,
    selected: &mut Option<i64>,
    ahead: Option<&(dyn Fn(u64) -> bool + Sync)>,
    attachment_id: i64,
) -> Result<Option<AskedAttachment>> {
    let idle = ahead.is_none();
    let (message_id, section, size) = ctx
        .db
        .read(move |conn| {
            conn.query_row(
                "SELECT message_id, imap_section, size FROM attachments WHERE id = ?1",
                rusqlite::params![attachment_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .map_err(Into::into)
        })
        .await?;
    let size = size.map_or(u64::MAX / 4, |size| size.max(0) as u64);
    if ahead.is_some_and(|ahead| !ahead(size)) {
        return Ok(None);
    }
    let section = section.ok_or_else(|| CoreError::NotFound("attachment IMAP section".into()))?;
    let message = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("message {message_id}")))?;
    let (folder_id, uid) = message
        .folder_id
        .zip(message.uid)
        .ok_or_else(|| CoreError::NotFound("remote attachment location".into()))?;
    if *selected != Some(folder_id) {
        if !idle {
            return Ok(None);
        }
        let folder = ctx
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
        *selected = None;
        select_folder_for_remote_read(ctx, session, &folder).await?;
        *selected = Some(folder_id);
    }
    if !remote_location_is_current(ctx, message_id, folder_id, uid).await? {
        return Err(CoreError::NotFound(
            "remote attachment location changed while fetching".into(),
        ));
    }
    let uid =
        u32::try_from(uid).map_err(|_| CoreError::NotFound("remote attachment location".into()))?;
    let part = attachment_location(ctx, session, idle, message_id, folder_id, uid, section).await?;
    let Some(part) = part else { return Ok(None) };
    let dir = crate::attachment_cache_dir(
        &ctx.db,
        &ctx.paths,
        message.account_id,
        message_id,
        attachment_id,
    )
    .await?;
    let section = imap::AskedSection::ask(session, uid, &part).await?;
    Ok(Some(AskedAttachment {
        section,
        name: part.section,
        size,
        dir,
    }))
}

/// Where IMAP finds the attachment at `section`. Only a current plan says
/// whether the part is all of its message's body, so an older one is read
/// again from BODYSTRUCTURE and kept. When that can't be parsed, the part is
/// read as every part was before plans said so, as a part of a multipart.
/// None is when the server has to say and the connection isn't `idle`.
async fn attachment_location(
    ctx: &SyncCtx,
    session: &mut Session,
    idle: bool,
    message_id: i64,
    folder_id: i64,
    uid: u32,
    section: String,
) -> Result<Option<crate::mime::PartLocation>> {
    let stored = ctx
        .db
        .read(move |conn| repo::messages::mime_plan(conn, message_id))
        .await?
        .filter(|plan| plan.version == crate::mime::MIME_PLAN_VERSION);
    let plan = match stored {
        Some(plan) => Some(plan),
        None if !idle => return Ok(None),
        None => match imap::fetch_mime_plans_batch(session, &[uid]).await {
            Ok(plans) => {
                let plan = plans
                    .into_iter()
                    .find(|fetched| fetched.uid == uid)
                    .map(|fetched| fetched.plan);
                if let Some(discovered) = plan.as_ref() {
                    keep_discovered_plan(ctx, message_id, folder_id, uid, discovered.clone())
                        .await?;
                }
                plan
            }
            Err(CoreError::ImapParse(_)) => None,
            Err(error) => return Err(error),
        },
    };
    Ok(Some(
        plan.and_then(|plan| plan.part_location(&section))
            .unwrap_or(crate::mime::PartLocation {
                section,
                whole_body: false,
            }),
    ))
}

/// Fetch bodies for a set of messages, one after the other, grouped by folder
/// so each folder is selected once. Idempotent: already-cached messages are
/// skipped, so a retry after a partial failure only refetches what's missing.
async fn fetch_bodies_batch(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    ids: &[i64],
) -> Result<()> {
    use std::collections::HashMap;
    // folder_id -> [(uid, message_id)]
    let mut by_folder: HashMap<i64, Vec<(u32, i64)>> = HashMap::new();
    for &message_id in ids {
        let row = ctx
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id))
            .await?;
        let Some(row) = row else { continue };
        if row.body_state == "cached" {
            continue;
        }
        let (Some(folder_id), Some(uid)) = (row.folder_id, row.uid) else {
            // `request_body` marks the row fetching before it reaches this
            // worker. A local-only/orphaned row cannot be fetched remotely,
            // so release it as failed instead of leaving an endless skeleton.
            body_failures::release_all(ctx, config.id, [message_id], BodyFailure::Failed).await;
            continue;
        };
        by_folder
            .entry(folder_id)
            .or_default()
            .push((uid as u32, message_id));
    }

    for (folder_id, mut items) in by_folder {
        let folder = ctx
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?;
        let Some(folder) = folder else {
            // Folder row gone (deleted/renamed mid-flight): don't fail the whole
            // batch - just release these back to "none" for a later retry.
            let ids = items.iter().map(|(_, m)| *m);
            body_failures::release_all(ctx, config.id, ids, BodyFailure::Failed).await;
            continue;
        };
        select_folder_for_remote_read(ctx, session.as_mut().ok_or(CoreError::Offline)?, &folder)
            .await?;
        items.sort_unstable_by_key(|(uid, _)| *uid);
        for (uid, message_id) in items {
            if !remote_location_is_current(ctx, message_id, folder_id, i64::from(uid)).await? {
                // It moved. The end of the request asks for it once more.
                continue;
            }
            if let Err(e) =
                fetch_selective_content(ctx, config, session, message_id, folder_id, uid, true)
                    .await
            {
                tracing::warn!(message_id, error = %e, "priority content fetch failed; releasing");
                record_content_failure(ctx, message_id, &e).await;
                body_failures::release_all(ctx, config.id, [message_id], BodyFailure::of(&e)).await;
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Best-effort reset of message body_state back to "none" (release for retry).
async fn reset_bodies_none(ctx: &SyncCtx, ids: impl Iterator<Item = i64>) {
    for message_id in ids {
        let _ = ctx
            .db
            .write(move |conn| {
                // A batch may cache earlier messages before a later one fails.
                // Do not roll successful siblings back to `none`.
                conn.execute(
                    "UPDATE messages SET body_state = 'none'
                     WHERE id = ?1 AND body_state = 'fetching'",
                    rusqlite::params![message_id],
                )?;
                Ok(())
            })
            .await;
    }
}

/// Select a folder only while its persisted UID namespace still matches the
/// server. A mismatch invalidates every saved UID in that folder, so clear the
/// map before allowing any later read to retry.
async fn select_folder_for_remote_read(
    ctx: &SyncCtx,
    session: &mut Session,
    folder: &Folder,
) -> Result<()> {
    let selected = imap::select(session, &folder.path).await?;
    if selected.uid_validity != folder.uidvalidity {
        let folder_id = folder.id;
        let folder_name = folder.path.clone();
        let expected_uidvalidity = folder.uidvalidity;
        let remote_uidvalidity = selected.uid_validity;
        let remote_uidnext = selected.uid_next;
        let account_id = folder.account_id;
        let failures = ctx.body_failures.clone();
        let released = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let current = repo::folders::get(&tx, folder_id)?;
                let mut released = Vec::new();
                if current.as_ref().is_some_and(|current| {
                    current.path == folder_name && current.uidvalidity == expected_uidvalidity
                }) {
                    repo::folders::reset_uid_mappings(&tx, folder_id)?;
                    repo::folders::set_uid_state(
                        &tx,
                        folder_id,
                        remote_uidvalidity,
                        remote_uidnext,
                    )?;
                    // The bodies the reader waits for can't be read by
                    // their old UIDs: it says so (#1116). Each failure holds
                    // until sync finds the message's new UID.
                    let claimed = tx
                        .prepare(
                            "SELECT id FROM messages
                             WHERE folder_id = ?1 AND body_state = 'fetching'",
                        )?
                        .query_map([folder_id], |row| row.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    released = body_failures::release_in(
                        &tx,
                        &failures,
                        account_id,
                        claimed.into_iter().map(|id| (id, BodyFailure::Failed)),
                    )?;
                }
                tx.commit()?;
                Ok(released)
            })
            .await?;
        body_failures::announce(ctx, released);
        return Err(CoreError::Imap(format!(
            "folder UIDVALIDITY changed before remote read: expected {:?}, selected {:?}",
            folder.uidvalidity, selected.uid_validity
        )));
    }

    let folder_id = folder.id;
    let folder_name = folder.path.clone();
    let uidvalidity = folder.uidvalidity;
    let still_current = ctx
        .db
        .read(move |conn| {
            Ok(repo::folders::get(conn, folder_id)?.is_some_and(|current| {
                current.path == folder_name && current.uidvalidity == uidvalidity
            }))
        })
        .await?;
    if !still_current {
        return Err(CoreError::NotFound(
            "folder changed while selecting remote mailbox".into(),
        ));
    }
    Ok(())
}

async fn remote_location_is_current(
    ctx: &SyncCtx,
    message_id: i64,
    folder_id: i64,
    uid: i64,
) -> Result<bool> {
    ctx.db
        .read(move |conn| {
            Ok(current_body_row(conn, message_id)?.is_some_and(|current| {
                current.folder_id == Some(folder_id) && current.uid == Some(uid)
            }))
        })
        .await
}

async fn imap_credentials(ctx: &SyncCtx, config: &AccountConfig) -> Result<ImapCredentials> {
    match config.auth_kind {
        AuthKind::Password => {
            let password =
                credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password).await?;
            Ok(ImapCredentials::Password {
                user: config.username.clone(),
                password,
            })
        }
        AuthKind::Oauth2 => Ok(ImapCredentials::XOAuth2 {
            user: config.username.clone(),
            access_token: access_token(ctx, config).await?,
        }),
        AuthKind::Device => Err(device_sign_in_is_exchange_only()),
    }
}

/// The error of a protocol that has no sign-in with the computer's Kerberos
/// ticket, which only Exchange accounts use.
pub(crate) fn device_sign_in_is_exchange_only() -> CoreError {
    CoreError::Auth("only Exchange accounts sign in with the computer's Kerberos sign-in".into())
}

/// The account whose OAuth tokens `config` signs in with; see
/// [`repo::accounts::token_owner`].
pub(crate) async fn token_owner(db: &Db, config: &AccountConfig) -> Result<i64> {
    if !config.is_shared_mailbox() {
        return Ok(config.id);
    }
    let config = config.clone();
    db.read(move |conn| repo::accounts::token_owner(conn, &config))
        .await
}

/// The OAuth access token `config` signs in with: its own, or a shared
/// mailbox's Outlook account's.
pub(crate) async fn access_token(ctx: &SyncCtx, config: &AccountConfig) -> Result<String> {
    let owner = token_owner(&ctx.db, config).await?;
    ctx.tokens.access_token(owner, config.provider).await
}

/// Drop the access token a server rejected for `config`, so the next sign-in
/// refreshes it, unless another connection did already.
pub(crate) async fn invalidate_rejected(
    ctx: &SyncCtx,
    config: &AccountConfig,
    rejected: &str,
) -> Result<()> {
    let owner = token_owner(&ctx.db, config).await?;
    ctx.tokens.invalidate_rejected(owner, rejected).await;
    Ok(())
}

async fn run_actor(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<SyncCmd>,
    pool_tx: mpsc::Sender<()>,
    hist_tx: mpsc::Sender<()>,
    mut settings_rx: watch::Receiver<AccountSettings>,
    folder_checks: FolderChecks,
) {
    let account_id = config.id;
    crate::events::sync_diagnostic("imap_worker", Some(account_id), "started");
    tracing::debug!(account_id, "sync actor started");
    let mut session: Option<Session> = None;
    // What the current connection offers, IDLE (push) among it. Re-probed on
    // every reconnect; `None` until the first successful connect.
    let mut capabilities: Option<imap::ServerCapabilities> = None;
    let mut inbox_pushed = PushedChanges::default();
    // Waits after failures other than the server asking to wait. Those the
    // account's pace keeps, for every connection of the account.
    let mut retry = pacing::Retry::default();
    let mut cycle: u64 = 0;
    let mut immediate_follow_up = false;
    let mut inbox_baseline: Option<InboxBaseline> = None;
    // The difference the last cycle was made for before a wait, see
    // [`before_waiting`].
    let mut synced_for: Option<Difference> = None;
    let mut listing = FolderListing::default();
    // When the last check of every folder began.
    let mut checked_at: Option<tokio::time::Instant> = None;
    // The last wait ended only because of a change made in the app.
    let mut nudged = false;
    let mut sync_waiters: Vec<oneshot::Sender<std::result::Result<(), String>>> = Vec::new();
    // When the next cycle is due, or `None` when the account checks only
    // when asked; only read by the waits below (any wake-up from a wait runs
    // a cycle immediately).
    let mut cycle_due: Option<tokio::time::Instant> = None;

    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, account_id, &mut rx, &mut sync_waiters).await {
        return;
    }

    loop {
        let mut only_changes = std::mem::take(&mut nudged);
        // 0. Keep a wait the server asked for, here or on another of the
        // account's connections.
        if ctx.pace.account(account_id).paused().is_some() {
            if let Some(s) = session.take() {
                imap::logout(s).await;
            }
            capabilities = None;
            if wait_out_pause(&ctx, account_id, &mut rx, &mut sync_waiters).await
                == PauseEnd::Shutdown
            {
                return;
            }
        }
        // 1. Ensure a connection.
        let connects = session.is_none();
        if connects {
            match connect_offered(&ctx, &config, Traffic::Little).await {
                Ok((mut s, offered)) => {
                    // Read once per connection, as it signs in; on error
                    // assume neither push nor LIST-STATUS.
                    let offered = match offered {
                        Some(offered) => offered,
                        None => imap::capabilities(&mut s).await.unwrap_or_default(),
                    };
                    capabilities = Some(offered);
                    listing.connected(offered);
                    inbox_pushed.open = None;
                    tracing::info!(
                        account_id,
                        idle = offered.idle,
                        list_status = offered.list_status,
                        "receive: connected"
                    );
                    session = Some(s);
                    ctx.bus.emit(CoreEvent::NetworkState { online: true });
                    set_state(&ctx, account_id, "syncing").await;
                }
                Err(e @ (CoreError::NeedsReauth | CoreError::Auth(_))) => {
                    crate::events::sync_diagnostic("imap_connect", Some(account_id), e.code());
                    tracing::warn!(
                        account_id,
                        incoming_host = %config.incoming_host,
                        error = %e,
                        "imap connect rejected at auth; marking needs_reauth"
                    );
                    set_state(&ctx, account_id, "needs_reauth").await;
                    // Checks waiting on this account learn at once that it
                    // needs a sign-in, rather than when they give up.
                    for waiter in sync_waiters.drain(..) {
                        let _ = waiter.send(Err("authentication required".into()));
                    }
                    // Wait for an external nudge before retrying auth. The
                    // same sign-in is refused on any network.
                    match recv_while_refused(&mut rx).await {
                        None | Some(SyncCmd::Shutdown) => return,
                        Some(SyncCmd::SyncNow { complete }) => {
                            if let Some(complete) = complete {
                                sync_waiters.push(complete);
                            }
                            continue;
                        }
                        Some(_) => continue,
                    }
                }
                Err(e @ CoreError::RateLimited { .. }) => {
                    crate::events::sync_diagnostic("imap_connect", Some(account_id), e.code());
                    tracing::warn!(account_id, error = %e, "receive: the server asked to wait");
                    note_limit(&ctx, account_id, &e);
                    continue;
                }
                Err(e) => {
                    crate::events::sync_diagnostic("imap_connect", Some(account_id), e.code());
                    tracing::warn!(account_id, error = %e, "imap connect failed");
                    ctx.bus.emit(CoreEvent::NetworkState { online: false });
                    let message = crate::shared_mailboxes::sync_failure(&config, &e);
                    set_state_error(&ctx, account_id, "offline", &message).await;
                    // As do checks of an account that can't be reached.
                    for waiter in sync_waiters.drain(..) {
                        let _ = waiter.send(Err(message.clone()));
                    }
                    // Never later than the next check would be.
                    let due = retry.failed(&e);
                    let settings = settings_rx.borrow().clone();
                    let due = match check_interval(&ctx.db, &settings).await {
                        Some(interval) => {
                            due.min(tokio::time::Instant::now() + pacing::varied(interval))
                        }
                        None => due,
                    };
                    if !wait_to_try_again(&mut rx, &mut sync_waiters, &retry, due).await {
                        return;
                    }
                    continue;
                }
            }
        }
        // Coalesce every command that arrived while connecting or while the
        // previous cycle was running. All Sync Now callers share the next
        // foreground Inbox pass instead of queuing duplicate full cycles.
        while let Ok(command) = rx.try_recv() {
            match command {
                SyncCmd::SyncNow { complete } => {
                    only_changes = false;
                    if let Some(complete) = complete {
                        sync_waiters.push(complete);
                    }
                }
                SyncCmd::Shutdown => {
                    if let Some(session) = session.take() {
                        imap::logout(session).await;
                    }
                    return;
                }
                SyncCmd::NetworkBack => only_changes = false,
                SyncCmd::RunActions => {}
                // AccountHandle routes these to the dedicated reader; keep the
                // arm defensive for direct/internal senders.
                SyncCmd::FetchBody { .. } => {}
            }
        }
        let Some(mut s) = session.take() else {
            tracing::error!(
                account_id,
                "sync actor lost its IMAP session before a cycle"
            );
            continue;
        };

        // 2. Run one cycle; on IMAP errors drop the session and reconnect.
        // Bulk body downloads run on the backfill pool's own connections, so a
        // cycle is only folder/header/flag/action work and stays short.
        tracing::debug!(account_id, cycle, "sync cycle start");
        // Before the settings are read, so a change that comes later needs
        // another sync for agents.
        let started = now_ms();
        let began = tokio::time::Instant::now();
        // Changes go out by themselves while the last check is young.
        let check_due = checked_at.map(|checked_at| checked_at + CHECKED_LATELY);
        let folder_opened = || {
            let checks = folder_checks.lock();
            !checks
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        };
        let lately = check_due.filter(|due| {
            only_changes
                && began < *due
                && !immediate_follow_up
                && sync_waiters.is_empty()
                && !settings_rx.has_changed().unwrap_or(false)
                && !folder_opened()
        });
        let alone = match lately {
            Some(_) => {
                let baseline = &mut inbox_baseline;
                large_step(send_changes(&ctx, &config, &mut s, &mut listing, baseline)).await
            }
            None => Ok(None),
        };
        let checked = !matches!(alone, Ok(Some(_)));
        let (settings, mut cycle_result) = match alone {
            Ok(Some((settings, rest))) => {
                // A new connection showed the account as syncing, which ends
                // with this.
                let rest = (!connects).then_some(rest);
                (settings, Ok(CycleEnd { more: false, rest }))
            }
            Err(error) => {
                let settings = current_settings(&ctx, account_id, &mut settings_rx).await;
                (settings, Err(error))
            }
            Ok(None) => {
                let (settings, start) = begin_cycle(&ctx, account_id, &mut settings_rx).await;
                listing.subscribed_only(settings.subscribed_folders_only);
                let foreground_only = !sync_waiters.is_empty();
                // Folders opened since the last cycle; a foreground pass leaves
                // them to the full one right after it.
                let checks = if foreground_only {
                    HashSet::new()
                } else {
                    std::mem::take(
                        &mut *folder_checks
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    )
                };
                let cycle_result = large_step(run_cycle(
                    &ctx,
                    &config,
                    &mut s,
                    &hist_tx,
                    &mut inbox_baseline,
                    &mut listing,
                    CycleMode {
                        started,
                        cycle,
                        foreground_only,
                        immediate_follow_up,
                        list_status: capabilities.is_some_and(|offered| offered.list_status),
                        inbox_pushed,
                        folders: FolderSync {
                            unsynced: settings.unsynced_folders.clone(),
                            checks: checks.clone(),
                        },
                    },
                    start,
                ))
                .await;
                // A cycle that failed checks them in the next one.
                if cycle_result.is_err() {
                    folder_checks
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend(checks);
                }
                (settings, cycle_result)
            }
        };
        tracing::debug!(
            account_id,
            cycle,
            ok = cycle_result.is_ok(),
            "sync cycle end"
        );
        let rest = match &mut cycle_result {
            Ok(end) => end.rest.take().ok_or(!end.more),
            Err(_) => Err(false),
        };
        let AtRest {
            app_interval,
            text_waits,
            inbox,
        } = match rest {
            Ok(rest) => rest,
            Err(idle) => rest_after(&ctx, account_id, idle).await,
        };
        // When the next check is due, varied a little so accounts on one
        // server don't check together.
        let interval = pacing::check_interval(&settings, app_interval);
        let next_check =
            || interval.map(|interval| tokio::time::Instant::now() + pacing::varied(interval));
        let mut rerun_immediately = false;
        let refused = matches!(
            cycle_result,
            Err(CoreError::NeedsReauth | CoreError::Auth(_))
        );
        match cycle_result {
            Ok(CycleEnd {
                more: work_remaining,
                ..
            }) => {
                retry.reset();
                ctx.pace.account(account_id).reached();
                session = Some(s);
                if checked {
                    cycle_due = next_check();
                    cycle += 1;
                    inbox_pushed = PushedChanges::default();
                    immediate_follow_up = work_remaining;
                    if !work_remaining {
                        checked_at = Some(began);
                    }
                } else {
                    // The check that the changes went without.
                    cycle_due = cycle_due.into_iter().chain(check_due).min();
                }
                // Historical content is explicitly background work. It may
                // continue for hours without keeping the foreground account
                // state (and the top-bar spinner) stuck on syncing.
                if text_waits {
                    let _ = pool_tx.try_send(());
                }
                // Continue the same logical synchronization, without an idle
                // transition between bounded slices.
                rerun_immediately = work_remaining;
                for waiter in sync_waiters.drain(..) {
                    let _ = waiter.send(Ok(()));
                }
            }
            Err(CoreError::NeedsReauth) | Err(CoreError::Auth(_)) => {
                cycle_due = next_check();
                imap::logout(s).await;
                set_state(&ctx, account_id, "needs_reauth").await;
                for waiter in sync_waiters.drain(..) {
                    let _ = waiter.send(Err("authentication required".into()));
                }
            }
            Err(e @ CoreError::RateLimited { .. }) => {
                // Step 0 waits, and answers the checks that waited for this one.
                tracing::warn!(account_id, error = %e, "receive: the server asked to wait");
                imap::logout(s).await;
                note_limit(&ctx, account_id, &e);
                continue;
            }
            Err(e) => {
                tracing::warn!(account_id, error = %e, "sync cycle failed");
                imap::logout(s).await;
                ctx.bus.emit(CoreEvent::NetworkState { online: false });
                let message = crate::shared_mailboxes::sync_failure(&config, &e);
                set_state_error(&ctx, account_id, "offline", &message).await;
                for waiter in sync_waiters.drain(..) {
                    let _ = waiter.send(Err(message.clone()));
                }
                // Try again soon, sooner the first times, as a dropped
                // connection is usually the network; never later than the
                // next check would be.
                let due = retry.failed(&e);
                let due = next_check().map_or(due, |check| check.min(due));
                if !wait_to_try_again(&mut rx, &mut sync_waiters, &retry, due).await {
                    return;
                }
                continue;
            }
        }

        if rerun_immediately {
            continue;
        }

        // 3. Wait for new mail (IDLE), the next cycle, or an immediate command.
        // The backfill pool drains bodies on its own connections, so the actor
        // is free to IDLE even while thousands of bodies are still downloading.
        // An account set not to use push checks at its interval instead.
        let use_idle = pacing::push(&settings)
            && capabilities.is_some_and(|offered| offered.idle)
            && session.is_some();

        if use_idle {
            // After a cycle the selected mailbox may be sent/drafts/etc, and
            // IDLE needs a selected mailbox, so re-SELECT the inbox first. v1
            // pushes on the inbox only; other folders arrive via the full cycle.
            match inbox {
                Some(inbox) => {
                    let Some(mut s) = session.take() else {
                        capabilities = None;
                        continue;
                    };
                    let messages = inbox_baseline.and_then(|baseline| baseline.messages);
                    let looked = before_waiting(&mut s, &inbox, messages, synced_for).await;
                    match looked {
                        Ok((difference, unasked, _)) if difference.is_some() => {
                            tracing::info!(
                                account_id,
                                "receive: the Inbox changed since its sync, syncing again",
                            );
                            synced_for = difference;
                            inbox_pushed.add_all(&unasked);
                            session = Some(s);
                        }
                        Ok((_, mut unasked, selected)) => {
                            // Cap IDLE at the next full cycle, which looks
                            // into every folder and at what no push tells of,
                            // clamped to IDLE_MAX as an upper safety bound.
                            // Checks further apart than that IDLE again until
                            // due.
                            let waited = loop {
                                let max = cycle_due
                                    .map_or(IDLE_MAX, |due| {
                                        due.saturating_duration_since(tokio::time::Instant::now())
                                    })
                                    .min(IDLE_MAX)
                                    .max(std::time::Duration::from_secs(1));
                                tracing::info!(
                                    account_id,
                                    max_secs = max.as_secs(),
                                    "receive: waiting in IDLE for new mail",
                                );
                                let returns =
                                    |command: &SyncCmd| matches!(command, SyncCmd::NetworkBack);
                                let wait =
                                    imap::idle_wait(s, &mut rx, max, returns, Some(&mut unasked));
                                match wait.await {
                                    Ok((again, imap::IdleOutcome::Timeout))
                                        if unasked.news().is_none()
                                            && cycle_due.is_none_or(|due| {
                                                due > tokio::time::Instant::now()
                                                    + std::time::Duration::from_secs(1)
                                            }) =>
                                    {
                                        s = again;
                                    }
                                    waited => break waited,
                                }
                            };
                            synced_for = unasked.before_wait.then_some(Difference {
                                newest: 0,
                                messages: unasked.messages,
                            });
                            match waited {
                                Ok((s, outcome)) => {
                                    session = Some(s);
                                    listing.still_open = Some((inbox.path, selected));
                                    // With the answer to DONE too.
                                    inbox_pushed.add_all(&unasked);
                                    inbox_pushed.open = (unasked.came > 0 && !unasked.removals)
                                        .then_some(OpenInbox {
                                            messages: unasked.messages,
                                            came: unasked.came,
                                        });
                                    match outcome {
                                        // A change pushed by the server: fall
                                        // through, next iteration syncs now.
                                        imap::IdleOutcome::Activity(change) => {
                                            tracing::info!(
                                                account_id,
                                                ?change,
                                                "receive: IDLE signaled activity, syncing now",
                                            );
                                            inbox_pushed.add(change);
                                        }
                                        // Backstop timeout or a sync/action
                                        // nudge: next iteration runs a cycle.
                                        imap::IdleOutcome::Timeout
                                        | imap::IdleOutcome::Command(SyncCmd::NetworkBack) => {}
                                        imap::IdleOutcome::Command(SyncCmd::RunActions) => {
                                            nudged = unasked.change().is_none();
                                        }
                                        imap::IdleOutcome::Command(SyncCmd::SyncNow {
                                            complete,
                                        }) => {
                                            if let Some(complete) = complete {
                                                sync_waiters.push(complete);
                                            }
                                        }
                                        imap::IdleOutcome::Command(SyncCmd::FetchBody {
                                            message_id,
                                        }) => {
                                            // It opens the message's folder.
                                            inbox_pushed.open = None;
                                            listing.still_open = None;
                                            if let Err(e) = fetch_one_body(
                                                &ctx,
                                                &config,
                                                &mut session,
                                                message_id,
                                            )
                                            .await
                                            {
                                                tracing::warn!(
                                                    account_id,
                                                    error = %e,
                                                    "priority body fetch failed"
                                                );
                                            }
                                        }
                                        imap::IdleOutcome::Command(SyncCmd::Shutdown)
                                        | imap::IdleOutcome::ChannelClosed => {
                                            if let Some(s) = session.take() {
                                                imap::logout(s).await;
                                            }
                                            return;
                                        }
                                    }
                                }
                                Err(e) => {
                                    // Session was consumed by idle_wait; drop
                                    // IDLE state and reconnect next iteration.
                                    tracing::warn!(account_id, error = %e, "idle failed");
                                    capabilities = None;
                                    ctx.bus.emit(CoreEvent::NetworkState { online: false });
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(account_id, error = %e, "select inbox for idle failed");
                            note_limit(&ctx, account_id, &e);
                            imap::logout(s).await;
                            capabilities = None;
                        }
                    }
                }
                None => {
                    // No inbox row yet (first onboarding): short wait, then run
                    // a full cycle so the inbox lands promptly.
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(IDLE_FALLBACK_SECS),
                        rx.recv(),
                    )
                    .await
                    {
                        Ok(None) | Ok(Some(SyncCmd::Shutdown)) => {
                            if let Some(s) = session.take() {
                                imap::logout(s).await;
                            }
                            return;
                        }
                        _ => {}
                    }
                }
            }
        } else {
            // Poll path: servers without IDLE, and accounts set not to use
            // push, check at the account's interval. A connection that would
            // wait long is closed: servers drop idle ones, after 30 minutes
            // or sooner, and an open one takes one of the account's
            // connections.
            if cycle_due.is_none_or(|due| {
                due.saturating_duration_since(tokio::time::Instant::now()) > KEEP_OPEN_MOST
            }) && let Some(s) = session.take()
            {
                imap::logout(s).await;
                capabilities = None;
            }
            let waiting_since = tokio::time::Instant::now();
            let mut deadline = cycle_due;
            let mut returned = false;
            loop {
                let next = async {
                    match deadline {
                        Some(deadline) => tokio::time::timeout_at(deadline, rx.recv()).await,
                        None => Ok(rx.recv().await),
                    }
                };
                match next.await {
                    Err(_) => {
                        // Timer fired: next iteration runs a full cycle.
                        break;
                    }
                    Ok(None) | Ok(Some(SyncCmd::Shutdown)) => {
                        if let Some(s) = session.take() {
                            imap::logout(s).await;
                        }
                        return;
                    }
                    Ok(Some(SyncCmd::SyncNow { complete })) => {
                        if let Some(complete) = complete {
                            sync_waiters.push(complete);
                        }
                        break;
                    }
                    Ok(Some(SyncCmd::NetworkBack)) => {
                        // An account that checks only when asked, or whose
                        // sign-in was refused, goes on waiting.
                        if !refused && cycle_due.is_some() {
                            returned = true;
                            break;
                        }
                    }
                    Ok(Some(SyncCmd::RunActions)) => {
                        nudged = true;
                        break;
                    }
                    Ok(Some(SyncCmd::FetchBody { message_id })) => {
                        if session.is_some() {
                            if let Err(e) =
                                fetch_one_body(&ctx, &config, &mut session, message_id).await
                            {
                                tracing::warn!(
                                    account_id,
                                    error = %e,
                                    "priority body fetch failed"
                                );
                                deadline = Some(tokio::time::Instant::now());
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
            // The server may have dropped a connection that waited a while.
            // Finding out now replaces it quietly instead of failing the
            // check.
            if (returned || waiting_since.elapsed() >= STALE_AFTER)
                && let Some(s) = session.as_mut()
                && let Err(error) = if returned {
                    imap::answers(s).await
                } else {
                    imap::noop(s).await
                }
            {
                tracing::info!(account_id, %error, "receive: the connection closed while waiting");
                session = None;
                capabilities = None;
            }
        }
    }
}

pub(crate) async fn set_state(ctx: &SyncCtx, account_id: i64, state: &str) {
    set_state_inner(ctx, account_id, state, None, None).await;
}

pub(crate) async fn set_state_error(ctx: &SyncCtx, account_id: i64, state: &str, error: &str) {
    set_state_inner(ctx, account_id, state, Some(error), None).await;
}

/// The account waits because its server asked to: the state says why and
/// until when.
pub(crate) async fn set_throttled(ctx: &SyncCtx, account_id: i64, pause: &Pause) {
    set_state_inner(
        ctx,
        account_id,
        "throttled",
        Some(&pause.reason),
        Some(pause.until_ms),
    )
    .await;
}

/// The account's settings for the next piece of work of a worker, from the
/// store. What a worker stores as complete is compared with the stored
/// settings, and those sent to the worker can be older: two changes can be sent
/// in the opposite order, and a change during a restart of the worker isn't
/// sent to it. Those sent wake the worker, and serve only if the store can't be
/// read.
pub(crate) async fn current_settings(
    ctx: &SyncCtx,
    account_id: i64,
    sent: &mut watch::Receiver<AccountSettings>,
) -> AccountSettings {
    // Seen before the read, so that a later change wakes the worker again.
    let sent = sent.borrow_and_update().clone();
    match ctx
        .db
        .read(move |conn| repo::accounts::get_config(conn, account_id))
        .await
    {
        Ok(stored) => stored.map_or(sent, |config| config.settings),
        Err(error) => {
            tracing::warn!(account_id, %error, "could not read the account's settings");
            sent
        }
    }
}

/// How long the account waits between checks for new mail, as its settings
/// say, or `None` when it checks only when asked.
pub(crate) async fn check_interval(
    db: &Db,
    settings: &crate::models::AccountSettings,
) -> Option<std::time::Duration> {
    super::pacing::check_interval(settings, configured_sync_interval(db).await)
}

/// How a wait the server asked for ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PauseEnd {
    /// The wait is over.
    Over,
    /// Someone asked for a check, and sync had chosen the wait itself.
    Asked,
    Shutdown,
}

/// Waits out the wait the account's server asked for, which the account's
/// state shows meanwhile. A check someone asks for ends a wait sync chose
/// itself. During one the server named, it's answered at once with why the
/// account waits, as are the checks that waited for this sync.
pub(crate) async fn wait_out_pause(
    ctx: &SyncCtx,
    account_id: i64,
    rx: &mut mpsc::Receiver<SyncCmd>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
) -> PauseEnd {
    let pace = ctx.pace.account(account_id);
    loop {
        let Some(pause) = pace.paused() else {
            return PauseEnd::Over;
        };
        set_throttled(ctx, account_id, &pause).await;
        for waiter in waiters.drain(..) {
            let _ = waiter.send(Err(pause.reason.clone()));
        }
        match tokio::time::timeout_at(pause.until, rx.recv()).await {
            // Another connection may have made the wait longer.
            Err(_) => {}
            Ok(None | Some(SyncCmd::Shutdown)) => return PauseEnd::Shutdown,
            Ok(Some(SyncCmd::SyncNow { complete })) => match pace.asked() {
                None => {
                    waiters.extend(complete);
                    return PauseEnd::Asked;
                }
                Some(pause) => {
                    if let Some(complete) = complete {
                        let _ = complete.send(Err(pause.reason));
                    }
                }
            },
            // Queued actions keep until the wait is over. After the device
            // slept, it may be.
            Ok(Some(SyncCmd::RunActions | SyncCmd::NetworkBack | SyncCmd::FetchBody { .. })) => {}
        }
    }
}

/// Waits until `due` to try the account's server again, or until sooner when
/// a command wants the server. Checks someone asks for meanwhile join
/// `waiters`, for the try to answer. Returns false when the account shuts
/// down.
async fn wait_to_try_again(
    rx: &mut mpsc::Receiver<SyncCmd>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    retry: &pacing::Retry,
    mut due: tokio::time::Instant,
) -> bool {
    loop {
        match tokio::time::timeout_at(due, rx.recv()).await {
            Err(_) => return true,
            Ok(None | Some(SyncCmd::Shutdown)) => return false,
            Ok(Some(SyncCmd::SyncNow { complete })) => waiters.extend(complete),
            Ok(Some(SyncCmd::RunActions | SyncCmd::NetworkBack | SyncCmd::FetchBody { .. })) => {}
        }
        due = retry.sooner(due);
    }
}

/// Waits for the account's turn to connect when many accounts start
/// together. Anything asked of the account goes at once. Returns false when
/// the account shuts down.
pub(crate) async fn wait_for_turn(
    ctx: &SyncCtx,
    account_id: i64,
    rx: &mut mpsc::Receiver<SyncCmd>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
) -> bool {
    let Some(mut turn) = ctx.pace.account(account_id).take_start() else {
        return true;
    };
    loop {
        let command = tokio::select! {
            biased;
            command = rx.recv() => command,
            () = turn.comes() => return true,
        };
        return match command {
            // Its turn comes in any case.
            Some(SyncCmd::NetworkBack) => continue,
            Some(SyncCmd::RunActions | SyncCmd::FetchBody { .. }) => true,
            None | Some(SyncCmd::Shutdown) => false,
            Some(SyncCmd::SyncNow { complete }) => {
                waiters.extend(complete);
                true
            }
        };
    }
}

/// The next command of an account whose sign-in the server refused, which
/// the network's return doesn't change.
pub(crate) async fn recv_while_refused(rx: &mut mpsc::Receiver<SyncCmd>) -> Option<SyncCmd> {
    loop {
        match rx.recv().await {
            Some(SyncCmd::NetworkBack) => {}
            command => return command,
        }
    }
}

/// Notes a server's request to wait, which every connection of the account
/// then keeps, and returns the wait. Other errors return `None`.
pub(crate) fn note_limit(ctx: &SyncCtx, account_id: i64, error: &CoreError) -> Option<Pause> {
    matches!(error, CoreError::RateLimited { .. })
        .then(|| ctx.pace.account(account_id).limited(error))
}

/// Note that a sync of the account that started at `started` stored all the
/// mail its Inbox had by then. A check in the background tells of what
/// arrives after it while the app isn't running (see
/// `Core::announce_missed`), and the app shows it as the account's last
/// check.
/// Settle the rules that waited too long for a body (#238), such as one the
/// server wouldn't send: what can't be told doesn't match, and the held
/// notifications show.
pub(crate) async fn settle_waiting_rules(ctx: &SyncCtx, account_id: i64) {
    let settled = ctx
        .db
        .write_telling(move |conn| {
            let ids =
                crate::rules::overdue(conn, account_id, now_ms() - crate::rules::WAIT_LIMIT_MS)?;
            if ids.is_empty() {
                return Ok(((Vec::new(), Vec::new()), false));
            }
            let tx = conn.transaction()?;
            let (mut touched, mut fresh) = (Vec::new(), Vec::new());
            for id in ids {
                if let Some(resumed) = crate::rules::give_up(&tx, id)? {
                    touched.push(resumed.thread_id);
                    if resumed.announced {
                        fresh.push(resumed.thread_id);
                    }
                }
            }
            tx.commit()?;
            Ok(((touched, fresh), true))
        })
        .await;
    match settled {
        Ok((touched, fresh)) => {
            if !touched.is_empty() {
                ctx.bus.emit(CoreEvent::MailUpdated {
                    thread_ids: touched,
                });
            }
            if !fresh.is_empty() {
                ctx.bus.emit(CoreEvent::MailNew {
                    account_id,
                    thread_ids: fresh,
                });
            }
        }
        Err(error) => tracing::warn!(account_id, %error, "receive: settling rules failed"),
    }
}

pub(crate) async fn caught_up(ctx: &SyncCtx, account_id: i64, started: i64) {
    let noted = ctx
        .db
        .write_telling(move |conn| {
            repo::accounts::set_caught_up(conn, account_id, started)?;
            // The event tells of it. Nothing that follows the writes reads it.
            Ok(((), false))
        })
        .await;
    match noted {
        Ok(()) => tell_caught_up(ctx, account_id, started),
        Err(error) => {
            tracing::warn!(account_id, %error, "could not note how far a sync caught up");
        }
    }
}

/// Tells that a sync of the account that started at `at` is complete.
pub(crate) fn tell_caught_up(ctx: &SyncCtx, account_id: i64, at: i64) {
    ctx.sync_baseline.completed(account_id, at);
    ctx.bus.emit(CoreEvent::AccountCaughtUp { account_id, at });
}

async fn set_state_inner(
    ctx: &SyncCtx,
    account_id: i64,
    state: &str,
    error: Option<&str>,
    retry_at: Option<i64>,
) {
    // Before the state is stored, so that no agent reads the next state with
    // the sync of before. Each time, as each failure can hide new mail.
    if !matches!(state, "idle" | "syncing") {
        ctx.sync_baseline.stopped(account_id);
    }
    if state == "syncing" {
        let account = ctx.pace.account(account_id);
        let began = account.check_begins();
        let shows = ctx
            .db
            .write_telling(move |conn| begin_check(conn, &account, account_id, began))
            .await;
        if shows.unwrap_or(false) {
            tell_syncing(ctx, account_id, began.elapsed());
        }
        return;
    }
    let pace = ctx.pace.clone();
    let st = state.to_string();
    let error = error.map(str::to_owned);
    let event_error = error.clone();
    let changed = ctx
        .db
        .write_telling(move |conn| {
            let error = error.as_deref();
            let stored = store_end(conn, &pace, account_id, &st, error, retry_at)?;
            Ok((stored.changed, stored.tells))
        })
        .await
        .unwrap_or(false);
    if changed {
        tell_state(ctx, account_id, state, event_error, retry_at);
    }
}

struct StoredState {
    changed: bool,
    /// Whether it changed for those who follow the writes too.
    tells: bool,
}

/// Stores `state`, which ends the account's check. That comes first: a check
/// whose time to show came just now is stored after this, and must see that it
/// is over.
fn store_end(
    conn: &Connection,
    pace: &pacing::Pace,
    account_id: i64,
    state: &str,
    error: Option<&str>,
    retry_at: Option<i64>,
) -> Result<StoredState> {
    pace.checked(account_id);
    store_state(conn, account_id, state, error, retry_at)
}

/// The account's check that began at `began` begins, or goes on with another
/// pass. An account at rest goes on showing that until [`showing_checks`] finds
/// that the check takes long. Any other shows the check at once, as after a new
/// sign-in or when its server is back. Returns whether the app is to hear of it,
/// and whether those who follow the writes are.
fn begin_check(
    conn: &Connection,
    account: &pacing::AccountPace,
    account_id: i64,
    began: tokio::time::Instant,
) -> Result<(bool, bool)> {
    if repo::accounts::sync_state(conn, account_id)?.as_deref() == Some("idle") {
        return Ok((false, false));
    }
    account.show_check(began);
    let stored = store_state(conn, account_id, "syncing", None, None)?;
    Ok((stored.changed, stored.tells))
}

/// Runs `worker`, which checks the account's mail, and shows each check that
/// takes long. All in one task, so that nothing is stored once the worker was
/// stopped, and a check that is over soon wakes nothing.
pub(crate) fn showing_checks(
    ctx: SyncCtx,
    account_id: i64,
    worker: impl Future<Output = ()> + Send + 'static,
) -> impl Future<Output = ()> + Send + 'static {
    /// A worker that was stopped checks nothing any more.
    struct Ends(Arc<pacing::AccountPace>);
    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.check_ends();
        }
    }

    let worker = large_step(worker);
    async move {
        let account = Ends(ctx.pace.account(account_id));
        tokio::select! {
            // First, as it begins and ends the checks.
            biased;
            () = worker => {}
            () = show_long_checks(&ctx, &account.0, account_id) => {}
        }
    }
}

/// Waits until a check has run for [`CHECK_SHOWS_AFTER`] that doesn't show, and
/// returns when it began. Nothing tells it of a check that begins or ends: the
/// worker does both, and each time that ran, this is asked next.
async fn long_check(account: &pacing::AccountPace) -> tokio::time::Instant {
    type Waits = (tokio::time::Instant, std::pin::Pin<Box<tokio::time::Sleep>>);
    let mut waits: Option<Waits> = None;
    std::future::poll_fn(|context| {
        let Some(began) = account.hidden_check() else {
            waits = None;
            return std::task::Poll::Pending;
        };
        let (_, shows) = match &mut waits {
            Some(waits) if waits.0 == began => waits,
            waits => {
                let shows = tokio::time::sleep_until(began + CHECK_SHOWS_AFTER);
                waits.insert((began, Box::pin(shows)))
            }
        };
        shows.as_mut().poll(context).map(|()| began)
    })
    .await
}

async fn show_long_checks(ctx: &SyncCtx, pace: &Arc<pacing::AccountPace>, account_id: i64) {
    loop {
        let began = long_check(pace).await;
        let (account, told, ran) = (pace.clone(), ctx.clone(), began.elapsed());
        let shown = ctx
            .db
            .write_telling(move |conn| {
                if !account.show_check(began) {
                    return Ok(((), false));
                }
                let stored = store_state(conn, account_id, "syncing", None, None)?;
                // From here, so that the end of the check can't be told before.
                if stored.changed {
                    tell_syncing(&told, account_id, ran);
                }
                Ok(((), stored.tells))
            })
            .await;
        if let Err(error) = shown {
            tracing::warn!(account_id, %error, "could not show that the account syncs");
            // Not again for this check.
            pace.show_check(began);
        }
    }
}

fn store_state(
    conn: &Connection,
    account_id: i64,
    state: &str,
    error: Option<&str>,
    retry_at: Option<i64>,
) -> Result<StoredState> {
    let before = repo::accounts::sync_state(conn, account_id)?;
    let changed =
        repo::accounts::update_sync_state_with_error(conn, account_id, state, error, retry_at)?;
    // A check that begins or ends leaves what follows the writes at rest. An
    // account that signs in again, or has to, doesn't.
    let checks = |state: &str| matches!(state, "syncing" | "idle");
    let only_checks = checks(state) && before.as_deref().is_some_and(checks);
    Ok(StoredState {
        changed,
        tells: changed && !only_checks,
    })
}

fn tell_state(
    ctx: &SyncCtx,
    account_id: i64,
    state: &str,
    error: Option<String>,
    retry_at: Option<i64>,
) {
    ctx.bus.emit(CoreEvent::AccountState {
        account_id,
        sync_state: state.to_string(),
        sync_error: error,
        sync_retry_at: retry_at,
        checked_for_ms: 0,
    });
}

/// The check has run for `ran`.
fn tell_syncing(ctx: &SyncCtx, account_id: i64, ran: std::time::Duration) {
    ctx.bus.emit(CoreEvent::AccountState {
        account_id,
        sync_state: "syncing".into(),
        sync_error: None,
        sync_retry_at: None,
        checked_for_ms: u32::try_from(ran.as_millis()).unwrap_or(u32::MAX),
    });
}

/// Notes that a check begins, and reads the account's settings and what its
/// cycle starts from, all in one job: each job wakes the store's thread and
/// this one. Without what it starts from, the cycle reads it itself.
async fn begin_cycle(
    ctx: &SyncCtx,
    account_id: i64,
    sent: &mut watch::Receiver<AccountSettings>,
) -> (AccountSettings, Option<CycleStart>) {
    // Seen before the read, so that a later change wakes the worker again.
    let sent = sent.borrow_and_update().clone();
    let account = ctx.pace.account(account_id);
    let began = account.check_begins();
    let begun = ctx
        .db
        .write_telling(move |conn| {
            let (shows, tells) = begin_check(conn, &account, account_id, began)?;
            let config = repo::accounts::get_config(conn, account_id);
            let start = CycleStart::read(conn, account_id);
            Ok(((shows, config, start.ok()), tells))
        })
        .await;
    match begun {
        Ok((shows, config, start)) => {
            if shows {
                tell_syncing(ctx, account_id, began.elapsed());
            }
            let settings = match config {
                Ok(stored) => stored.map_or(sent, |config| config.settings),
                Err(error) => {
                    tracing::warn!(account_id, %error, "could not read the account's settings");
                    sent
                }
            };
            (settings, start)
        }
        Err(error) => {
            tracing::warn!(account_id, %error, "could not note that the account syncs");
            (sent, None)
        }
    }
}

/// Reads what the wait after a cycle needs, and with `idle` shows that the
/// account is at rest.
async fn rest_after(ctx: &SyncCtx, account_id: i64, idle: bool) -> AtRest {
    if !idle {
        let read = ctx.db.read(move |conn| AtRest::read(conn, account_id));
        return read.await.unwrap_or_else(|_| AtRest::unknown());
    }
    let pace = ctx.pace.clone();
    let ended = ctx
        .db
        .write_telling(move |conn| {
            let rest = AtRest::read(conn, account_id)?;
            let stored = store_end(conn, &pace, account_id, "idle", None, None)?;
            Ok(((rest, stored.changed), stored.tells))
        })
        .await;
    match ended {
        Ok((rest, changed)) => {
            if changed {
                tell_state(ctx, account_id, "idle", None, None);
            }
            rest
        }
        Err(error) => {
            tracing::warn!(account_id, %error, "could not read what the wait needs");
            set_state(ctx, account_id, "idle").await;
            AtRest::unknown()
        }
    }
}

/// Build the authoritative per-account foreground/background snapshot for
/// `get_sync_status`. Historical work is deliberately separate from the
/// account's foreground readiness state. Its counts read all the account's
/// mail, so it is built when asked for and not as mail comes in.
pub async fn status_for_account(db: &Db, account_id: i64) -> Result<SyncStatus> {
    db.read(move |conn| {
        let account = repo::accounts::get(conn, account_id)?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        let cutoff = repo::accounts::get_config(conn, account_id)?
            .and_then(|config| config.settings.mail_history.cutoff_ms_at(now_ms()));
        // Mail waits for its text under an IMAP UID or a Gmail id, so only
        // those accounts hold any. For the others the count read all their
        // mail to find none, whenever SQLite did not expect that.
        let content = match account.mail_protocol {
            MailProtocol::Gmail | MailProtocol::Imap => {
                repo::messages::content_progress_since(conn, account_id, cutoff)?
            }
            MailProtocol::Jmap
            | MailProtocol::Pop3
            | MailProtocol::Exchange
            | MailProtocol::Graph
            | MailProtocol::Local => repo::messages::ContentProgress {
                done: 0,
                total: 0,
                failed: 0,
            },
        };
        let gmail = account.mail_protocol == MailProtocol::Gmail;
        let (header_done, header_total): (i64, i64) = match account.mail_protocol {
            MailProtocol::Gmail => conn.query_row(
                "SELECT COALESCE(backfill_done, 0), 1
                 FROM gmail_sync_state WHERE account_id = ?1
                 UNION ALL SELECT 0, 1
                 WHERE NOT EXISTS (SELECT 1 FROM gmail_sync_state WHERE account_id = ?1)
                 LIMIT 1",
                rusqlite::params![account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?,
            // The folders the history worker fills, as `repo::folders::list`
            // shows them.
            MailProtocol::Imap | MailProtocol::Jmap => conn.query_row(
                "SELECT COALESCE(SUM(backfill_done), 0), COUNT(*)
                 FROM folders
                 WHERE account_id = ?1 AND COALESCE(role, '') <> 'all'
                   AND selectable = 1 AND missing_on_server = 0
                   AND (jmap_id IS NOT NULL) = ?2",
                rusqlite::params![account_id, account.mail_protocol == MailProtocol::Jmap],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?,
            // The folders whose listing is done, of those the account syncs.
            MailProtocol::Exchange | MailProtocol::Graph => {
                let unsynced = repo::accounts::get_config(conn, account_id)?
                    .map(|config| config.settings.unsynced_folders)
                    .unwrap_or_default();
                repo::ews::synced_folders(conn, account_id)?
                    .into_iter()
                    .filter(|folder| {
                        repo::folders::always_synced(&folder.path, folder.role.as_deref())
                            || !unsynced.contains(&folder.path)
                    })
                    .fold((0, 0), |(done, total), folder| {
                        let listed = folder.item_state.is_some() && !folder.listing;
                        (done + i64::from(listed), total + 1)
                    })
            }
            // POP3 downloads whole messages in its foreground sync, and
            // imported mail has nothing to download.
            MailProtocol::Pop3 | MailProtocol::Local => (0, 0),
        };
        let header_failed: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM sync_failures sf
             JOIN folders f ON f.id = sf.folder_id
             WHERE sf.account_id = ?1 AND sf.stage = 'header' AND sf.attempts > 0
               AND (?2 = 1 OR COALESCE(f.role, '') <> 'all')",
            rusqlite::params![account_id, gmail],
            |row| row.get(0),
        )?;
        let (indexed, index_total): (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(embedding_state = 'done'), 0), COUNT(*)
             FROM messages
             WHERE account_id = ?1 AND body_state = 'cached'",
            rusqlite::params![account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let background = if header_done < header_total || header_failed > 0 {
            Some(SyncBackgroundProgress {
                phase: if header_failed > 0 {
                    "retrying"
                } else {
                    "headers"
                }
                .into(),
                done: header_done.max(0) as u64,
                total: header_total.max(0) as u64,
                failed: header_failed.max(0) as u64,
            })
        } else if content.done < content.total {
            Some(SyncBackgroundProgress {
                phase: if content.failed > 0 {
                    "retrying"
                } else {
                    "content"
                }
                .into(),
                done: content.done,
                total: content.total,
                failed: content.failed,
            })
        } else if indexed < index_total {
            Some(SyncBackgroundProgress {
                phase: "indexing".into(),
                done: indexed.max(0) as u64,
                total: index_total.max(0) as u64,
                failed: 0,
            })
        } else {
            None
        };

        Ok(SyncStatus {
            account_id,
            foreground_phase: if account.sync_state == "syncing" {
                "inbox".into()
            } else {
                "idle".into()
            },
            state: account.sync_state,
            background,
        })
    })
    .await
}

pub(crate) async fn connect(ctx: &SyncCtx, config: &AccountConfig) -> Result<Session> {
    let (session, _) = connect_offered(ctx, config, Traffic::Little).await?;
    Ok(session)
}

/// [`connect`] for `traffic`, with what the server offers, unless it didn't
/// say.
async fn connect_offered(
    ctx: &SyncCtx,
    config: &AccountConfig,
    traffic: Traffic,
) -> Result<(Session, Option<imap::ServerCapabilities>)> {
    let session = sign_in(ctx, config, traffic).await;
    // How signing in went decides when work in the background signs in again.
    let pace = ctx.pace.account(config.id);
    match &session {
        Ok(_) => pace.signed_in(),
        Err(CoreError::NeedsReauth | CoreError::Auth(_)) => pace.sign_in_refused(),
        Err(_) => {}
    }
    session
}

/// [`connect`] for work in the background. After the server refused the
/// account's sign-in, only one connection signs in again, once the wait is
/// over; the rest give up for now as if refused too.
async fn connect_in_background(
    ctx: &SyncCtx,
    config: &AccountConfig,
    traffic: Traffic,
) -> Result<Session> {
    if !ctx.pace.account(config.id).may_sign_in() {
        return Err(CoreError::NeedsReauth);
    }
    let (session, _) = connect_offered(ctx, config, traffic).await?;
    Ok(session)
}

/// [`connect_in_background`] for the headers of older mail.
async fn connect_for_history(ctx: &SyncCtx, config: &AccountConfig) -> Result<Session> {
    let account_id = config.id;
    let left = ctx
        .db
        .read(move |conn| repo::folders::history_left(conn, account_id))
        .await?;
    let traffic = if left >= HEADERS_WORTH_PACKING {
        Traffic::Bulk
    } else {
        Traffic::Little
    };
    connect_in_background(ctx, config, traffic).await
}

async fn sign_in(
    ctx: &SyncCtx,
    config: &AccountConfig,
    traffic: Traffic,
) -> Result<(Session, Option<imap::ServerCapabilities>)> {
    crate::events::sync_diagnostic("imap_credentials", Some(config.id), "loading");
    let creds = imap_credentials(ctx, config).await?;
    let used_token = creds.access_token().map(str::to_owned);
    crate::events::sync_diagnostic("imap_connect", Some(config.id), "connecting");
    match imap::connect_offered(
        traffic,
        config.proxy_owner(),
        &config.incoming_host,
        config.incoming_port,
        creds,
        &config.settings.connection,
    )
    .await
    {
        Err(error)
            if config.auth_kind == AuthKind::Oauth2
                && matches!(&error, CoreError::NeedsReauth | CoreError::Auth(_)) =>
        {
            // The provider can invalidate an access token before its advertised
            // expiry. Refresh once before pausing the account for interactive
            // reauthentication; Exchange auth rejection occurs before mailbox
            // selection, so reconnecting here cannot replay a mutation.
            tracing::info!(
                account_id = config.id,
                provider = ?config.provider,
                "IMAP rejected cached OAuth token; refreshing once"
            );
            if let Some(used_token) = &used_token {
                invalidate_rejected(ctx, config, used_token).await?;
            }
            let creds = imap_credentials(ctx, config).await?;
            match imap::connect_offered(
                traffic,
                config.proxy_owner(),
                &config.incoming_host,
                config.incoming_port,
                creds,
                &config.settings.connection,
            )
            .await
            {
                // Refused with a fresh token from a working sign-in: the
                // Outlook account can't open the shared mailbox, which
                // signing in again won't change.
                Err(error @ (CoreError::NeedsReauth | CoreError::Auth(_)))
                    if config.is_shared_mailbox() =>
                {
                    Err(CoreError::Other(crate::shared_mailboxes::sync_failure(
                        config, &error,
                    )))
                }
                result => result,
            }
        }
        result => result,
    }
}

/// Sends the changes made in the app, and has no folder checked for them. That
/// takes a server that made each of them, said where the mail went, and told
/// of nothing else. Returns `None` if a check has to follow at once.
async fn send_changes(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    listing: &mut FolderListing,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<Option<(AccountSettings, AtRest)>> {
    let account_id = config.id;
    let mut moves = Vec::new();
    if ctx
        .db
        .read(move |conn| queue::any_due(conn, account_id))
        .await?
    {
        let open = listing.still_open.take();
        let made = queue::execute_due_from(ctx, config, session, listing.offered, open).await?;
        if !made.settled || made.slice.due_remaining {
            return Ok(None);
        }
        moves = made.moves;
    }
    let (stored, rest) = ctx
        .db
        .read(move |conn| {
            let config = repo::accounts::get_config(conn, account_id)?;
            Ok((config, AtRest::read(conn, account_id)?))
        })
        .await?;
    let (Some(stored), Some(inbox)) = (stored, &rest.inbox) else {
        return Ok(None);
    };
    if let Some(messages) = inbox_baseline
        .as_mut()
        .and_then(|baseline| baseline.messages.as_mut())
    {
        for made in moves {
            if made.from == inbox.id {
                *messages = messages.saturating_sub(made.messages);
            } else if made.to == inbox.id && made.followed {
                *messages = messages.saturating_add(made.messages);
            }
        }
    }
    Ok(Some((stored.settings, rest)))
}

/// One sync cycle: replay queued actions, then sync every folder's headers,
/// flags, and expunges. Bulk bodies are NOT fetched here - the backfill pool
/// downloads them concurrently on its own connections; this only nudges it.
#[allow(clippy::too_many_arguments)]
async fn run_cycle(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    hist_tx: &mpsc::Sender<()>,
    inbox_baseline: &mut Option<InboxBaseline>,
    listing: &mut FolderListing,
    mode: CycleMode,
    start: Option<CycleStart>,
) -> Result<CycleEnd> {
    let CycleMode {
        started,
        cycle,
        foreground_only,
        immediate_follow_up,
        list_status,
        inbox_pushed,
        folders: folder_sync,
    } = mode;
    let account_id = config.id;
    let still_open = listing.still_open.take();

    // The folder list: first thing, then once it is FOLDER_LIST_INTERVAL old.
    let listed_now = !immediate_follow_up && listing.due(tokio::time::Instant::now());
    // New mail in the Inbox goes before all other questions as the app starts,
    // on a new connection and when the server tells of it. Changes made here
    // go to the server before that.
    let inbox_first = std::mem::take(&mut listing.new_connection) || inbox_pushed.arrivals;
    let known_inbox = start
        .as_ref()
        .filter(|start| inbox_first && !immediate_follow_up && !start.changes_due)
        .and_then(|start| {
            let mut folders = start.folders.iter();
            folders.find(|folder| folder.selectable && folder.role.as_deref() == Some(roles::INBOX))
        });
    let (mut open_inbox, mut brought) = (None, None);
    if let Some(inbox) = known_inbox {
        let open = inbox_pushed.open;
        let first = begin_with_inbox(ctx, config, session, inbox, open, inbox_baseline).await?;
        open_inbox = Some((inbox.path.clone(), first.selected));
        brought = first.brought;
    }
    if listed_now {
        discover_folders(ctx, config, session, listing.subscribed_only).await?;
        listing.listed_at = Some(tokio::time::Instant::now());
        // A Microsoft account's automatic replies live in its mailbox
        // settings. Reading them never fails a sync.
        if config.provider == Provider::Microsoft
            && let Err(error) = crate::auto_replies::read_back_from_graph(ctx, account_id).await
        {
            tracing::warn!(account_id, %error, "Microsoft automatic replies failed");
        }
    }

    // A new folder list makes what was read before it old, and so does new mail.
    let start = match start.filter(|_| !listed_now && brought.is_none()) {
        Some(start) => start,
        None => {
            ctx.db
                .read(move |conn| CycleStart::read(conn, account_id))
                .await?
        }
    };
    let CycleStart {
        folders,
        mut known,
        changes_due,
    } = start;

    // Sync order: inbox first, then sent/drafts, then the rest. Folders this
    // device leaves out wait until they're opened (#253).
    let mut ordered: Vec<&Folder> = folders
        .iter()
        .filter(|folder| folder.selectable && folder_sync.includes(folder))
        .collect();
    ordered.sort_by_key(|f| match f.role.as_deref() {
        Some(roles::INBOX) => 0,
        Some(roles::SENT) => 1,
        Some(roles::DRAFTS) => 2,
        Some(roles::ARCHIVE) => 3,
        _ => 4,
    });

    // Give queued mutations one bounded turn before checking Inbox. This keeps
    // an Inbox catch-up from starving moves while the following Inbox pass
    // ensures a large mutation queue cannot starve newly arrived mail.
    let mut action_slice = queue::ActionSliceResult::default();
    if changes_due {
        // They can be in any folder.
        let opened_since = open_inbox.take().is_some();
        let still_open = still_open.filter(|_| !opened_since);
        let offered = listing.offered;
        let made = queue::execute_due_from(ctx, config, session, offered, still_open).await?;
        action_slice = made.slice;
        known = ctx
            .db
            .read(move |conn| repo::folders::server_statuses(conn, account_id))
            .await?;
    }

    // Every fifth cycle re-checks read state and removals in every folder but
    // those with a mod-sequence: without one, STATUS does not report stars,
    // labels, or a message read while another was marked unread. In between,
    // a folder is opened only when the server reports a change, and
    // re-checked for whatever of it new mail does not explain. A manual check
    // opens the Inbox, so it needs no report.
    let full = !immediate_follow_up && cycle > 0 && cycle.is_multiple_of(5);
    let pass = Pass {
        full,
        complete: full && listing.compare_all_due(tokio::time::Instant::now()),
    };
    let mut reported = if foreground_only {
        HashMap::new()
    } else {
        report_folders(session, &ordered, list_status, listing).await
    };
    if !pass.full && one_number_for_all(&reported) {
        for status in reported.values_mut() {
            status.mod_sequence = None;
        }
    }
    let check = |folder: &Folder, known: &HashMap<i64, repo::folders::ServerStatus>, full: bool| {
        FolderCheck {
            flags: full,
            removals: full,
            reported: reported.get(&folder.path).copied(),
            known: known.get(&folder.id).copied(),
            highest: None,
            whole: false,
        }
    };
    // A special-use \All mailbox repeats messages stored in other folders.
    let others: Vec<&Folder> = ordered
        .iter()
        .copied()
        .filter(|folder| !matches!(folder.role.as_deref(), Some(roles::INBOX | roles::ALL)))
        .collect();
    let synced: Vec<i64> = ordered
        .iter()
        .filter(|folder| folder.role.as_deref() != Some(roles::ALL))
        .map(|folder| folder.id)
        .collect();
    // An opened folder left out of sync is brought up to date in full.
    let opened = |folder: &Folder| folder_sync.checks.contains(&folder.id);
    let plan = AfterInbox {
        account_id,
        inbox: None,
        pass,
        opens: foreground_only
            || action_slice.due_remaining
            || others.iter().any(|folder| opened(folder)),
        // A foreground pass opens none of them.
        others: others
            .iter()
            .filter(|_| !foreground_only)
            .map(|folder| (folder.id, check(folder, &known, opened(folder))))
            .collect(),
        synced: synced.clone(),
    };

    let mut inbox_forward_remaining = false;
    let mut retries_remaining = false;
    let inbox = ordered
        .iter()
        .copied()
        .find(|f| f.role.as_deref() == Some(roles::INBOX));
    let mut settled = None;
    if let Some(inbox) = inbox {
        // Reload must also reconcile existing Inbox messages, even when the
        // next full pass is several cycles away, and so must changes the
        // server pushed during IDLE.
        let mut inbox_check = check(inbox, &known, foreground_only);
        let full = inbox_check.in_full(pass);
        (inbox_check.flags, inbox_check.removals) = (full, full);
        inbox_check.whole = full;
        inbox_check.flags |= inbox_pushed.flags;
        inbox_check.removals |= inbox_pushed.removals;
        let selected = match open_inbox.filter(|(path, _)| *path == inbox.path) {
            Some((_, selected)) => selected,
            None => imap::select(session, &inbox.path).await?,
        };
        if brought.is_none()
            && let Some(quiet) =
                QuietInbox::of(inbox, &selected, &inbox_check, inbox_baseline.as_ref())
        {
            settled = settle_inbox(ctx, plan.clone().with(inbox, started, Some(quiet))).await?;
        }
        if settled.is_some() {
            if let Some(baseline) = inbox_baseline.as_mut() {
                baseline.messages = Some(selected.exists);
            }
        } else {
            inbox_forward_remaining = sync_selected(
                ctx,
                config,
                session,
                inbox,
                selected,
                brought,
                inbox_check,
                hist_tx,
                inbox_baseline,
            )
            .await?;
        }
    }
    let Settled {
        known,
        mut refusals,
        history_waits,
        mail_due,
        rules_due,
        mut changes_due,
        rest,
        mut highest,
        ..
    } = match settled {
        Some(settled) => settled,
        None => {
            let plan = match inbox {
                Some(inbox) if !inbox_forward_remaining => plan.with(inbox, started, None),
                _ => AfterInbox {
                    opens: plan.opens || inbox_forward_remaining,
                    ..plan
                },
            };
            settle_inbox(ctx, plan)
                .await?
                .ok_or_else(|| CoreError::Other("the Inbox wasn't settled".into()))?
        }
    };
    if history_waits {
        let _ = hist_tx.try_send(());
    }
    if mail_due && let Some(inbox) = inbox {
        // The new mail the scan left to the failure ledger (#1080).
        retries_remaining = retry_new_mail(ctx, config, session, inbox).await?;
    }
    if rules_due || mail_due {
        settle_waiting_rules(ctx, account_id).await;
        changes_due = ctx
            .db
            .read(move |conn| repo::actions::has_due_except_send(conn, account_id, now_ms()))
            .await?;
    }
    // Rules and blocked senders file away mail that just arrived. Move it on
    // the server in this pass, not after the next wait for new mail.
    if !action_slice.due_remaining && changes_due {
        action_slice = queue::execute_due(ctx, config, session, listing.offered).await?;
        // Mail it moved can be the newest where it went.
        highest.clear();
        if let Some(baseline) = inbox_baseline.as_mut() {
            baseline.messages = None;
        }
    }

    // A manual Sync Now resolves at the foreground Inbox boundary. Finish any
    // remaining bounded action/Inbox work in an immediate normal pass.
    if foreground_only || action_slice.due_remaining || inbox_forward_remaining || retries_remaining
    {
        return Ok(CycleEnd::more(true));
    }

    let mut left_inbox = false;
    let mut folders_remaining = false;
    let mut refused = Vec::new();
    for folder in others {
        let plain = check(folder, &known, opened(folder));
        let full = plain.in_full(pass);
        let folder_check = FolderCheck {
            flags: full,
            removals: full,
            whole: full,
            highest: highest.get(&folder.id).copied(),
            ..plain
        };
        if !plain.opens(pass) {
            // The older mail of the folder can still be on the server, for
            // example after a new worker starts. The history worker waits
            // only for a wake-up or its next tick.
            if !folder.backfill_done {
                let _ = hist_tx.try_send(());
            }
            continue;
        }
        match sync_folder(
            ctx,
            config,
            session,
            folder,
            folder_check,
            hist_tx,
            inbox_baseline,
        )
        .await
        {
            Ok(forward_remaining) => {
                // A folder with more mail than one cycle reads, such as one
                // synced again, goes on in a follow-up cycle straight away.
                // One only opened isn't part of that cycle.
                folders_remaining |=
                    forward_remaining && repo::folders::syncs(folder, &folder_sync.unsynced);
                listing.refused_but_listed.remove(&folder.id);
                if refusals.remove(&folder.id).is_some() {
                    note_refusal(ctx, account_id, folder.id, None).await?;
                }
            }
            // The server turned down this folder alone, such as one renamed
            // or deleted since the folder list was read. The connection still
            // serves the others (RFC 9051 7.1).
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(
                    account_id,
                    folder = %folder.path,
                    %reply,
                    "folder sync refused"
                );
                refused.push((folder.id, reply));
            }
            Err(e) => {
                tracing::warn!(folder = %folder.path, error = %e, "folder sync failed");
                return Err(e); // connection likely broken; reconnect
            }
        }
        left_inbox = true;
    }
    if pass.complete {
        listing.compared_at = Some(tokio::time::Instant::now());
    }
    if rest.is_some() {
        return Ok(CycleEnd { more: false, rest });
    }
    if !list_status
        && left_inbox
        && let Some(inbox) = inbox
    {
        count_inbox(ctx, session, inbox).await?;
    }

    // A refused folder may be gone: reading the folder list again hides the
    // folders the server no longer has. One the list still had after its
    // first refusal waits for the list's next due read.
    let mut listed_new = false;
    let refused_ids = refused
        .iter()
        .map(|(folder_id, _)| *folder_id)
        .collect::<Vec<_>>();
    if listing.recheck(&refused_ids) {
        if !listed_now {
            discover_folders(ctx, config, session, listing.subscribed_only).await?;
            listing.listed_at = Some(tokio::time::Instant::now());
        }
        let known = folders
            .iter()
            .map(|folder| folder.id)
            .collect::<HashSet<_>>();
        let listed = ctx
            .db
            .read(move |conn| repo::folders::list(conn, Some(account_id)))
            .await?;
        // Folders new to the list, such as Gmail's under the names of its
        // new language, sync in a follow-up cycle straight away.
        listed_new = listed
            .iter()
            .any(|folder| folder.selectable && !known.contains(&folder.id));
        listing.refused_but_listed.extend(
            listed
                .iter()
                .map(|folder| folder.id)
                .filter(|folder_id| refused_ids.contains(folder_id)),
        );
    }
    // A folder the server turns down while the folder list still has it
    // shows what the server said, until a sync of it goes through (#979).
    for (folder_id, reply) in refused {
        if listing.refused_but_listed.contains(&folder_id) {
            note_refusal(ctx, account_id, folder_id, Some(reply)).await?;
        }
    }

    // Last, once every folder was compared.
    let moved_remaining = fetch_moved_mail(ctx, config, session, &synced).await?;
    Ok(CycleEnd::more(
        listed_new || folders_remaining || moved_remaining,
    ))
}

/// Whether the app has seen all the mail of `folder` that the server had as it
/// was selected, by the numbers of both.
fn nothing_came(folder: &Folder, selected: &imap::SelectedFolder, check: &FolderCheck) -> bool {
    folder.uidvalidity == selected.uid_validity
        && check
            .reported
            .is_none_or(|now| now.uid_validity.map(i64::from) == selected.uid_validity)
        && selected_highest_uid(selected)
            .is_some_and(|high| i64::from(high) <= folder.last_seen_uid)
        && folder.backfill_cursor.is_some()
}

/// An Inbox that stands as its last sync left it, by all the server says of
/// it, so that nothing needs fetching or comparing. The app's own row has to
/// be the same still when that is stored.
#[derive(Clone, Copy)]
struct QuietInbox {
    uid_validity: Option<i64>,
    uid_next: Option<i64>,
    last_seen_uid: i64,
    known: Option<repo::folders::ServerStatus>,
    /// Its counts, if the server reported any.
    reported: Option<imap::MailboxStatus>,
    /// Its mod-sequence, if that still stands.
    mod_sequence: Option<i64>,
}

impl QuietInbox {
    fn of(
        inbox: &Folder,
        selected: &imap::SelectedFolder,
        check: &FolderCheck,
        baseline: Option<&InboxBaseline>,
    ) -> Option<Self> {
        let baseline = baseline?;
        (nothing_came(inbox, selected, check)
            && baseline.uid_validity == selected.uid_validity
            && !baseline.removals_due
            && check.reconcile(0, 0, true) == (false, false))
            .then_some(Self {
                uid_validity: selected.uid_validity,
                uid_next: selected.uid_next,
                last_seen_uid: inbox.last_seen_uid,
                known: check.known,
                reported: check.reported,
                mod_sequence: check.mod_sequence(false),
            })
    }

    /// Whether the app still has it as it was.
    fn fits(&self, row: &Folder, known: Option<&repo::folders::ServerStatus>) -> bool {
        row.uidvalidity == self.uid_validity
            && row.last_seen_uid == self.last_seen_uid
            && row.backfill_cursor.is_some()
            && known == self.known.as_ref()
    }
}

/// What a cycle settles once it is through with the Inbox.
#[derive(Clone)]
struct AfterInbox {
    account_id: i64,
    /// The Inbox, whose mail by the time the cycle started is all here.
    inbox: Option<CaughtUp>,
    /// Whether the cycle goes on in any case.
    opens: bool,
    pass: Pass,
    /// The other folders it syncs, which it opens if they changed.
    others: Vec<(i64, FolderCheck)>,
    /// All it syncs.
    synced: Vec<i64>,
}

#[derive(Clone, Copy)]
struct CaughtUp {
    folder_id: i64,
    started: i64,
    /// What to store of an Inbox that no sync was made for.
    quiet: Option<QuietInbox>,
}

impl AfterInbox {
    fn with(self, inbox: &Folder, started: i64, quiet: Option<QuietInbox>) -> Self {
        Self {
            inbox: Some(CaughtUp {
                folder_id: inbox.id,
                started,
                quiet,
            }),
            ..self
        }
    }
}

/// What [`settle_inbox`] found.
struct Settled {
    /// Whether a quiet Inbox's count of mail only on the server changed.
    counted: bool,
    /// Whether older mail of a quiet Inbox can still be on the server.
    history_waits: bool,
    known: HashMap<i64, repo::folders::ServerStatus>,
    /// The newest UID the app has in each folder that the cycle opens.
    highest: HashMap<i64, i64>,
    /// The folders the server turned down before, which show what it said
    /// until a sync of them goes through (#979).
    refusals: HashMap<i64, String>,
    /// New mail that failed to come has its next try.
    mail_due: bool,
    /// Rules waited too long for a body.
    rules_due: bool,
    changes_due: bool,
    /// What the wait needs, if the cycle has nothing left to do. The account
    /// is shown at rest then.
    rest: Option<AtRest>,
    rests_now: bool,
}

/// Stores that the Inbox is caught up, with what the server said of a quiet
/// one, and looks for what is left to do, all in one transaction. When
/// nothing is, that ends the cycle, and the account is shown at rest. Most
/// checks end this way, and each job wakes two threads. Returns `None`, with
/// nothing stored, if a quiet Inbox changed here since the cycle read it.
async fn settle_inbox(ctx: &SyncCtx, plan: AfterInbox) -> Result<Option<Settled>> {
    let (account_id, caught_up) = (plan.account_id, plan.inbox);
    let pace = ctx.pace.clone();
    let settled = ctx
        .db
        .write_telling(move |conn| {
            let tx = conn.transaction()?;
            let settled = plan.settle(&tx, &pace)?;
            let Some((settled, tells)) = settled else {
                return Ok((None, false));
            };
            tx.commit()?;
            Ok((Some(settled), tells))
        })
        .await?;
    let Some(settled) = settled else {
        return Ok(None);
    };
    if settled.counted {
        ctx.bus
            .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
    }
    if let Some(CaughtUp { started, .. }) = caught_up {
        tell_caught_up(ctx, account_id, started);
    }
    if settled.rests_now {
        tell_state(ctx, account_id, "idle", None, None);
    }
    Ok(Some(settled))
}

impl AfterInbox {
    /// Also returns whether what follows the writes has anything to look at.
    fn settle(self, conn: &Connection, pace: &pacing::Pace) -> Result<Option<(Settled, bool)>> {
        let account_id = self.account_id;
        let known = repo::folders::server_statuses(conn, account_id)?;
        let (mut counted, mut history_waits, mut tells) = (false, false, false);
        if let Some(CaughtUp {
            folder_id,
            quiet: Some(quiet),
            ..
        }) = self.inbox
        {
            let row = repo::folders::get(conn, folder_id)?;
            let Some(row) = row.filter(|row| quiet.fits(row, known.get(&folder_id))) else {
                return Ok(None);
            };
            history_waits = !row.backfill_done;
            tells =
                repo::folders::set_uid_state(conn, folder_id, quiet.uid_validity, quiet.uid_next)?;
            if let Some(now) = quiet.reported {
                counted = repo::folders::set_server_counts(
                    conn,
                    folder_id,
                    Some(i64::from(now.messages)),
                    now.unseen.map(i64::from),
                    quiet.mod_sequence,
                )?;
                tells |= counted;
            }
        }
        let mut mail_due = false;
        if let Some(CaughtUp {
            folder_id, started, ..
        }) = self.inbox
        {
            // The event tells of it. Nothing that follows the writes reads it.
            repo::accounts::set_caught_up(conn, account_id, started)?;
            let due =
                repo::sync_failures::due_new_mail(conn, folder_id, now_ms(), LIVE_HEADER_TRIES, 1)?;
            mail_due = !due.is_empty();
        }
        // Settling them says what went wrong, if this does.
        let rules_due =
            crate::rules::overdue(conn, account_id, now_ms() - crate::rules::WAIT_LIMIT_MS)
                .map_or(true, |ids| !ids.is_empty());
        let changes_due = repo::actions::has_due_except_send(conn, account_id, now_ms())?;
        let refusals = repo::folders::sync_refusals(conn, Some(account_id))?;
        let mut highest = HashMap::new();
        for (folder_id, check) in &self.others {
            let known = known.get(folder_id).copied();
            if (FolderCheck { known, ..*check }).opens(self.pass) {
                let uid = repo::messages::max_uid_in_folder(conn, *folder_id)?;
                highest.insert(*folder_id, uid);
            }
        }
        let opens = self.opens || !highest.is_empty();
        let moved = || -> Result<bool> {
            let wanted = repo::sync_failures::wanted_copies(conn, account_id)?;
            Ok(wanted
                .iter()
                .any(|(folder_id, _)| self.synced.contains(folder_id)))
        };
        let mut rest = None;
        let mut rests_now = false;
        if !opens && !mail_due && !rules_due && !changes_due && !moved()? {
            // Otherwise the actor reads it itself.
            rest = AtRest::read(conn, account_id).ok();
            if rest.is_some() {
                let stored = store_end(conn, pace, account_id, "idle", None, None)?;
                rests_now = stored.changed;
                tells |= stored.tells;
            }
        }
        Ok(Some((
            Settled {
                counted,
                history_waits,
                known,
                highest,
                refusals,
                mail_due,
                rules_due,
                changes_due,
                rest,
                rests_now,
            },
            tells,
        )))
    }
}

/// Fetch the mail that left the folder the app had it in but is still on the
/// server: in another folder, or in the same one under a new UID, such as
/// after another device deleted it and took that back. It is a list update,
/// never new mail. `folders` are the ones this cycle syncs, in order. The
/// ledger keeps what a lost connection or a folder that can't be opened
/// leaves for the next check. Returns whether more is left than one check
/// takes.
async fn fetch_moved_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folders: &[i64],
) -> Result<bool> {
    let account_id = config.id;
    let mut more = false;
    let wanted = ctx
        .db
        .read(move |conn| repo::sync_failures::wanted_copies(conn, account_id))
        .await?;
    for &folder_id in folders {
        if !wanted.iter().any(|(folder, _)| *folder == folder_id) {
            continue;
        }
        // Mail the app has again, from this cycle's sync of the folders or
        // from the folder before this one, needs no other copy.
        let (folder, wanted) = ctx
            .db
            .write(move |conn| {
                repo::sync_failures::settle_copies(conn, account_id)?;
                Ok((
                    repo::folders::get(conn, folder_id)?,
                    repo::sync_failures::wanted_copies(conn, account_id)?,
                ))
            })
            .await?;
        let mut uids: Vec<u32> = wanted
            .into_iter()
            .filter(|(folder, _)| *folder == folder_id)
            .filter_map(|(_, uid)| u32::try_from(uid).ok())
            .collect();
        let Some(folder) = folder.filter(|_| !uids.is_empty()) else {
            continue;
        };
        let selected = match imap::select(session, &folder.path).await {
            Ok(selected) => selected,
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(account_id, folder = %folder.path, %reply, "folder refused");
                continue;
            }
            Err(error) => return Err(error),
        };
        // The folder's next sync starts over with its new UIDs.
        if let (Some(stored), Some(remote)) = (folder.uidvalidity, selected.uid_validity)
            && stored != remote
        {
            continue;
        }
        more |= uids.len() > HEADER_CHUNK;
        uids.truncate(HEADER_CHUNK);
        let ListedHeaders { headers, closed } =
            fetch_listed_headers(ctx, session, &folder, &uids, true, &[], None).await?;
        // The server may send changes to other messages along with them.
        let headers: Vec<FetchedHeader> = headers
            .into_iter()
            .filter(|header| uids.contains(&header.uid))
            .collect();
        uids.retain(|uid| !headers.iter().any(|header| header.uid == *uid));
        let (thread_ids, _) =
            store_headers(ctx, config, &folder, headers, None, NewHeaders::Found).await?;
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        // The server no longer has those that didn't come. Any it left out of
        // a FETCH it cut short count as failures by now.
        if !uids.is_empty() {
            ctx.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    repo::sync_failures::forget_copies(&tx, folder_id, |uid| {
                        !uids.iter().any(|gone| i64::from(*gone) == uid)
                    })?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        if let Some(closed) = closed {
            return Err(closed);
        }
    }
    Ok(more)
}

/// Notes on a folder what the server said when it turned down its sync, or
/// with `None` that a sync of it went through, and tells the app when that
/// changes what the folder shows (#979).
async fn note_refusal(
    ctx: &SyncCtx,
    account_id: i64,
    folder_id: i64,
    reply: Option<String>,
) -> Result<()> {
    let changed = ctx
        .db
        .write(move |conn| repo::folders::set_sync_refused(conn, folder_id, reply.as_deref()))
        .await?;
    if changed {
        ctx.bus
            .emit(CoreEvent::FolderRefusalsChanged { account_id });
    }
    Ok(())
}

/// Without LIST-STATUS nothing reports the Inbox's counts: STATUS should not
/// ask the selected mailbox (RFC 9051 6.3.11), which the Inbox is from IDLE
/// until another folder is opened. Once one is, ask, and keep the answer if
/// nothing arrived since the Inbox's sync, which recorded UIDNEXT. A server
/// whose SELECT reports no UIDNEXT leaves no way to tell, so it is not asked.
async fn count_inbox(ctx: &SyncCtx, session: &mut Session, inbox: &Folder) -> Result<()> {
    let id = inbox.id;
    let synced = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT uidvalidity, uidnext FROM folders WHERE id = ?1",
                rusqlite::params![id],
                |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
            )?)
        })
        .await?;
    let (Some(uid_validity), Some(uid_next)) = synced else {
        return Ok(());
    };
    let status = match imap::status(session, &inbox.path, false).await {
        Ok(status) => status,
        Err(error) => {
            tracing::debug!(folder = %inbox.path, %error, "Inbox STATUS failed");
            return Ok(());
        }
    };
    if status.uid_validity.map(i64::from) != Some(uid_validity)
        || status.uid_next.map(i64::from) != Some(uid_next)
    {
        return Ok(());
    }
    note_counts(ctx, inbox, status, None).await
}

/// The STATUS the server reports for each folder, by path. LIST-STATUS
/// answers for every folder in one command, or, when the account lists only
/// subscribed folders, for just the folders it syncs, so the server doesn't
/// count the mail of every folder it has. Without it, STATUS asks each
/// folder but the Inbox: RFC 9051 asks clients not to use STATUS on the
/// selected mailbox, which IDLE keeps the Inbox, and every cycle opens the
/// Inbox anyway. A folder without a report is synced as before.
async fn report_folders(
    session: &mut Session,
    folders: &[&Folder],
    list_status: bool,
    listing: &mut FolderListing,
) -> HashMap<String, imap::MailboxStatus> {
    if list_status {
        let paths = listing.subscribed_only.then(|| {
            folders
                .iter()
                .map(|folder| folder.path.as_str())
                .collect::<Vec<_>>()
        });
        let mut reported = imap::list_status(session, paths.as_deref(), listing.numbered).await;
        if listing.numbered && reported.as_ref().is_err_and(is_refusal) {
            reported = imap::list_status(session, paths.as_deref(), false).await;
            listing.numbered = reported.is_err();
        }
        listing.note_numbers(&reported);
        match reported {
            Ok(reported) => return reported,
            Err(error) => tracing::warn!(%error, "LIST-STATUS failed; asking each folder"),
        }
    }
    let mut reported = HashMap::new();
    for folder in folders {
        if matches!(folder.role.as_deref(), Some(roles::INBOX | roles::ALL)) {
            continue;
        }
        let mut status = imap::status(session, &folder.path, listing.numbered).await;
        if listing.numbered && status.as_ref().is_err_and(is_refusal) {
            status = imap::status(session, &folder.path, false).await;
            // Otherwise it's the folder that the server turns down.
            listing.numbered = status.is_err();
        }
        listing.note_numbers(&status);
        match status {
            Ok(status) => {
                reported.insert(folder.path.clone(), status);
            }
            // The folder's own sync reports a broken connection.
            Err(error) => tracing::debug!(folder = %folder.path, %error, "STATUS failed"),
        }
    }
    reported
}

/// Whether all folders have the same mod-sequence. It can be the account's
/// then rather than each folder's own, and any change would seem to be in
/// every folder. A check in full still goes by it: while it stands, nothing
/// changed anywhere.
fn one_number_for_all(reported: &HashMap<String, imap::MailboxStatus>) -> bool {
    let mut numbers = reported
        .values()
        .filter(|status| status.messages > 0)
        .map(|status| status.mod_sequence);
    let first = numbers.next().flatten();
    first.is_some() && numbers.clone().count() >= 2 && numbers.all(|number| number == first)
}

/// Which folders a cycle compares with the server.
#[derive(Clone, Copy, Debug, Default)]
struct Pass {
    /// All that have no mod-sequence to go by.
    full: bool,
    /// Those as well.
    complete: bool,
}

fn is_refusal(error: &CoreError) -> bool {
    matches!(error, CoreError::ImapRefused(_))
}

/// What a folder sync re-checks besides new mail.
#[derive(Clone, Copy, Debug, Default)]
struct FolderCheck {
    /// Read state and stars of the recent window.
    flags: bool,
    /// Messages removed from the folder.
    removals: bool,
    /// What the server reports for the folder now.
    reported: Option<imap::MailboxStatus>,
    /// What it reported when the folder was last synced.
    known: Option<repo::folders::ServerStatus>,
    /// The newest UID the app has in it, if that was read already.
    highest: Option<i64>,
    /// Whether that goes for all of its recent window, whatever the
    /// mod-sequence says.
    whole: bool,
}

impl FolderCheck {
    /// Whether the mod-sequence is the one the folder was compared at. `None`
    /// if either isn't known. A folder with a new UIDVALIDITY counts anew.
    fn numbered_as_before(&self) -> Option<bool> {
        let (now, known) = (self.reported?, self.known?);
        let same = now.mod_sequence? == known.highestmodseq?;
        Some(same && known.uidvalidity == now.uid_validity.map(i64::from))
    }

    /// The mod-sequence up to which every change is here, if the server can
    /// tell what changed after it. One that is higher than the server's own
    /// is from before the server went back to a backup.
    fn since(&self) -> Option<i64> {
        let (now, known) = (self.reported?, self.known?);
        let since = known.highestmodseq?;
        let counts_on = since <= now.mod_sequence?
            && known.uidvalidity == now.uid_validity.map(i64::from)
            && !self.whole;
        counts_on.then_some(since)
    }

    /// Whether the folder is compared in full in `pass`.
    fn in_full(&self, pass: Pass) -> bool {
        self.flags || pass.complete || (pass.full && self.since().is_none())
    }

    /// Whether the folder is opened in `pass`.
    fn opens(&self, pass: Pass) -> bool {
        self.in_full(pass) || !self.unchanged()
    }

    /// The mod-sequence to keep. One stands for everything in the folder, so
    /// only once all of it was `compared` with the server, or if it had been
    /// at the very same.
    fn mod_sequence(&self, compared: bool) -> Option<i64> {
        let settled = compared || self.numbered_as_before() == Some(true);
        self.reported?.mod_sequence.filter(|_| settled)
    }

    /// Whether the server reports exactly what it did at the last sync:
    /// nothing arrived, left, or was read or marked unread elsewhere.
    fn unchanged(&self) -> bool {
        let (Some(now), Some(known)) = (self.reported, self.known) else {
            return false;
        };
        known.uidvalidity.is_some()
            && known.uidvalidity == now.uid_validity.map(i64::from)
            && known.uidnext.is_some()
            && known.uidnext == now.uid_next.map(i64::from)
            && known.messages == Some(i64::from(now.messages))
            && known.unseen.is_some()
            && known.unseen == now.unseen.map(i64::from)
            && self.numbered_as_before() != Some(false)
    }

    /// Which of read state and removals to re-check once `arrivals` new
    /// messages, `unseen_arrivals` of them unread, were fetched: those asked
    /// for, and whatever part of a reported change the arrivals don't
    /// explain. A folder still catching up is compared once it has. A new
    /// mod-sequence can stand for any change. The server tells which flags
    /// changed `since` the one before, and those tell whether messages are
    /// marked as deleted.
    fn reconcile(&self, arrivals: u32, unseen_arrivals: u32, caught_up: bool) -> (bool, bool) {
        let baseline = self
            .known
            .and_then(|known| Some((known.messages?, known.unseen?)));
        let (Some((messages, unseen)), Some(now), true) = (baseline, self.reported, caught_up)
        else {
            return (self.flags, self.removals);
        };
        let unseen_explained = now
            .unseen
            .is_some_and(|now| unseen + i64::from(unseen_arrivals) == i64::from(now));
        let messages_explained = messages + i64::from(arrivals) == i64::from(now.messages);
        let other = self.numbered_as_before() == Some(false);
        (
            self.flags || other || !unseen_explained,
            self.removals || (other && self.since().is_none()) || !messages_explained,
        )
    }
}

/// When the receive actor reads the server's folder list (LIST) again, and
/// what it knows of the numbers the server reports for its folders.
#[derive(Debug, Default)]
struct FolderListing {
    /// When the folders were last listed.
    listed_at: Option<tokio::time::Instant>,
    /// Folders the server refused to open that a folder list read since
    /// still had. Refusing them again doesn't call for another LIST.
    refused_but_listed: HashSet<i64>,
    /// Whether the account lists only subscribed folders
    /// ([`AccountSettings::subscribed_folders_only`]).
    subscribed_only: bool,
    /// Whether to ask for mod-sequences on this connection.
    numbered: bool,
    /// The server answered a question for them before.
    numbers_came: bool,
    /// How many connections broke at such a question before that. After two
    /// it isn't asked again, or no check would ever get further.
    numbers_lost: u8,
    /// When every folder was last compared whatever its numbers said.
    compared_at: Option<tokio::time::Instant>,
    /// What the server of this connection offers.
    offered: Option<imap::ServerCapabilities>,
    /// No cycle ran on this connection yet.
    new_connection: bool,
    /// The Inbox, if it is open still since the wait.
    still_open: Option<queue::Opened>,
}

impl FolderListing {
    /// Whether the folder list is due: first thing, then once it is
    /// FOLDER_LIST_INTERVAL old. Time, not successful cycles, decides, so a
    /// failing cycle can't put it off.
    fn due(&self, now: tokio::time::Instant) -> bool {
        self.listed_at.is_none_or(|listed_at| {
            now.saturating_duration_since(listed_at) >= FOLDER_LIST_INTERVAL
        })
    }

    /// Whether every folder is due to be compared, whatever its numbers say.
    fn compare_all_due(&self, now: tokio::time::Instant) -> bool {
        self.compared_at.is_none_or(|compared_at| {
            now.saturating_duration_since(compared_at) >= COMPARE_ALL_INTERVAL
        })
    }

    /// Follow what the server of a new connection offers.
    fn connected(&mut self, offered: imap::ServerCapabilities) {
        self.offered = Some(offered);
        self.new_connection = true;
        self.still_open = None;
        self.numbered = offered.condstore && (self.numbers_came || self.numbers_lost < 2);
    }

    /// Note how a question for mod-sequences went, if it was one.
    fn note_numbers<T>(&mut self, answer: &Result<T>) {
        match answer {
            _ if !self.numbered => {}
            Ok(_) => self.numbers_came = true,
            // The connection stands.
            Err(CoreError::ImapRefused(_) | CoreError::RateLimited { .. }) => {}
            Err(_) => {
                self.numbers_lost = self.numbers_lost.saturating_add(1);
                self.numbered = false;
            }
        }
    }

    /// Follow the account's choice to list only subscribed folders. Changing
    /// it makes the folder list due at once.
    fn subscribed_only(&mut self, subscribed_only: bool) {
        if self.subscribed_only != subscribed_only {
            self.subscribed_only = subscribed_only;
            self.listed_at = None;
        }
    }

    /// Whether the folders the server just refused call for reading the
    /// folder list again: one it hasn't listed since may be gone.
    fn recheck(&self, refused: &[i64]) -> bool {
        refused
            .iter()
            .any(|folder_id| !self.refused_but_listed.contains(folder_id))
    }
}

/// Read the server's folder list into the account's folders. With
/// `subscribed_only` ([`AccountSettings::subscribed_folders_only`]), it lists
/// the folders [`crate::sync::folder_map::subscribed_only`] keeps, and the
/// others go from this device with their mail, which the server keeps.
pub(crate) async fn discover_folders(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    subscribed_only: bool,
) -> Result<()> {
    let account_id = config.id;
    ctx.bus.emit(CoreEvent::SyncProgress(SyncProgress {
        account_id,
        folder: String::new(),
        phase: "folders".into(),
        done: 0,
        total: 0,
    }));
    let mut remote = imap::list_folders(session).await?;
    // A LIST without folders can only be a server fault; keep them.
    let listed_any = !remote.is_empty();
    // Every folder the server has, those it doesn't list here among them.
    let mut on_server = None;
    let subscribed = if subscribed_only {
        match imap::list_subscribed(session, "*").await {
            Ok(subscribed) => Some(subscribed),
            // A server that keeps no subscriptions has every folder listed.
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(account_id, %reply, "folder subscriptions unavailable");
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    if let Some(subscribed) = subscribed {
        on_server = Some(
            remote
                .iter()
                .map(|folder| folder.name.clone())
                .collect::<HashSet<_>>(),
        );
        // The folders rules file into, and those chosen for roles such as
        // Sent (#252).
        let kept = ctx
            .db
            .read(move |conn| {
                let mut paths = HashSet::new();
                for folder_id in repo::rules::target_folders(conn, account_id)? {
                    paths.extend(repo::folders::get(conn, folder_id)?.map(|folder| folder.path));
                }
                if let Some(config) = repo::accounts::get_config(conn, account_id)? {
                    paths.extend(config.settings.folder_roles.into_values());
                }
                // Those of the Archive by date, which this app makes.
                for folder_id in repo::folders::archived(conn, account_id)? {
                    let folder = repo::folders::get(conn, folder_id)?;
                    let folder = folder.filter(|folder| folder.role.is_none());
                    paths.extend(folder.map(|folder| folder.path));
                }
                Ok(paths)
            })
            .await?;
        remote = crate::sync::folder_map::subscribed_only(remote, &subscribed, &kept);
    }
    let (unlisted, thread_ids) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut discovered = Vec::with_capacity(remote.len());
            let mut known_names = remote
                .iter()
                .map(|folder| folder.name.clone())
                .collect::<std::collections::HashSet<_>>();
            for rf in &remote {
                let role = crate::sync::folder_map::detect_role(rf);
                let selectable = crate::sync::folder_map::should_sync(rf, role);
                let permissions = crate::sync::folder_map::permissions(rf, role);
                let id = repo::folders::upsert_discovered(
                    &tx,
                    account_id,
                    &rf.name,
                    rf.delimiter.as_deref(),
                    role,
                    selectable,
                    permissions,
                )?;
                discovered.push((id, rf.name.clone(), rf.delimiter.clone()));
            }
            for rf in &remote {
                for ancestor in crate::sync::folder_map::ancestor_names(rf) {
                    if !known_names.insert(ancestor.clone()) {
                        continue;
                    }
                    let synthetic = imap::RemoteFolder {
                        name: ancestor,
                        delimiter: rf.delimiter.clone(),
                        attributes: vec!["noselect".into()],
                    };
                    let role = crate::sync::folder_map::detect_role(&synthetic);
                    let id = repo::folders::upsert_discovered(
                        &tx,
                        account_id,
                        &synthetic.name,
                        synthetic.delimiter.as_deref(),
                        role,
                        false,
                        repo::folders::FolderPermissions {
                            can_create_children: synthetic
                                .delimiter
                                .as_deref()
                                .is_some_and(|delimiter| !delimiter.is_empty()),
                            can_rename: false,
                            can_delete: false,
                            mail: MailRights::ALL,
                        },
                    )?;
                    discovered.push((id, synthetic.name, synthetic.delimiter));
                }
            }

            // LIST may return hierarchy containers with `\\Noselect`. They are
            // still first-class tree nodes even though they must never be
            // selected for synchronization.
            let ids_by_name = discovered
                .iter()
                .map(|(id, name, _)| (name.clone(), *id))
                .collect::<std::collections::HashMap<_, _>>();
            for (id, name, delimiter) in discovered {
                let parent_id = delimiter
                    .as_deref()
                    .filter(|delimiter| !delimiter.is_empty())
                    .and_then(|delimiter| name.rsplit_once(delimiter))
                    .and_then(|(parent, _)| ids_by_name.get(parent).copied());
                repo::folders::set_parent(&tx, id, parent_id)?;
            }
            let mut unlisted = Vec::new();
            if let Some(mut on_server) = on_server {
                let synced = remote
                    .iter()
                    .map(|folder| folder.name.clone())
                    .collect::<HashSet<_>>();
                unlisted =
                    repo::folders::unlisted(&tx, account_id, &on_server, &known_names, &synced)?;
                // The containers made up for listed folders aren't on the
                // server, and stay too.
                on_server.extend(known_names);
                known_names = on_server;
            }
            let mut put_back = Vec::new();
            if listed_any {
                put_back = repo::folders::mark_missing_on_server(&tx, account_id, &known_names)?;
            }
            // Folders chosen by hand for a role keep it over the server's
            // suggestions (#252).
            let chosen = repo::accounts::get_config(&tx, account_id)?
                .map(|config| config.settings.folder_roles)
                .unwrap_or_default();
            repo::folders::apply_chosen_roles(&tx, account_id, &chosen)?;
            tx.commit()?;
            Ok((unlisted, put_back))
        })
        .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    if !unlisted.is_empty() {
        crate::sync::forget_unlisted_folders(ctx, account_id, unlisted).await?;
    }
    Ok(())
}

/// Compares a folder without new mail with the server: asks all there is to
/// ask first, and then stores it in one transaction, which wakes the store's
/// thread and the worker once a folder. Returns `false`, with nothing stored,
/// if there is nothing to compare or the folder changed here meanwhile, and
/// with only [much mail](Compared::MuchGone) removed if that is gone.
#[allow(clippy::too_many_arguments)]
async fn compare_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    selected: &imap::SelectedFolder,
    check: &FolderCheck,
    hist_tx: &mpsc::Sender<()>,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<bool> {
    let (account_id, folder_id) = (config.id, folder.id);
    let (flags, mut removals) = check.reconcile(0, 0, true);
    let mut baseline = if folder.role.as_deref() == Some(roles::INBOX) {
        let baseline = inbox_baseline.as_mut();
        let Some(baseline) = baseline.filter(|kept| kept.uid_validity == selected.uid_validity)
        else {
            return Ok(false);
        };
        removals |= baseline.removals_due;
        baseline.removals_due = removals;
        baseline.messages = Some(selected.exists);
        Some(baseline)
    } else {
        None
    };
    if !flags && !removals {
        return Ok(false);
    }
    let since = check.since().filter(|_| flags);
    let highest = match check.highest {
        _ if since.is_some() => None,
        None if flags => Some(
            ctx.db
                .read(move |conn| repo::messages::max_uid_in_folder(conn, folder_id))
                .await?,
        ),
        highest => highest,
    }
    .filter(|_| flags);
    let mut kept = KeptFlags::default();
    let remote_flags = match (since, highest) {
        (Some(since), _) => match fetch_changed_flags(ctx, session, folder, since).await? {
            Some((stored, rest)) => {
                kept = stored;
                rest
            }
            None => return Ok(false),
        },
        (None, Some(highest)) => fetch_recent_flags(session, highest).await?,
        (None, None) => Vec::new(),
    };
    removals |=
        since.is_some() && (kept.search || remote_flags.iter().any(|(_, flags)| flags.deleted));
    let remote_uids = if removals {
        Some(imap::uid_search_undeleted(session).await?)
    } else {
        None
    };
    let (before, counts) = (folder.clone(), check.reported);
    // While older mail comes, its flags can be from before a change.
    let all = since.is_some() || (flags && removals);
    let mod_sequence = check.mod_sequence(all && folder.backfill_done);
    let uid_next = selected.uid_next;
    let compared = ctx
        .db
        .write_telling(move |conn| {
            let tx = conn.transaction()?;
            let same = repo::folders::get(&tx, folder_id)?.filter(|row| {
                row.uidvalidity == before.uidvalidity
                    && row.last_seen_uid == before.last_seen_uid
                    && row.backfill_cursor.is_some()
            });
            let Some(row) = same else {
                return Ok((Err(Vec::new()), false));
            };
            if let Some(highest) = highest
                && repo::messages::max_uid_in_folder(&tx, folder_id)? != highest
            {
                return Ok((Err(Vec::new()), false));
            }
            let changes = tx.total_changes();
            let mut threads = Vec::new();
            let stored = store_flags(&tx, &before, &remote_flags, &mut threads)?;
            if since.is_some() && stored.search && remote_uids.is_none() {
                return Ok((Err(Vec::new()), false));
            }
            let mut left = kept.left || stored.left;
            let mut missing = Vec::new();
            if let Some(uids) = remote_uids {
                match remove_gone(&tx, &before, &uids, true, &mut threads)? {
                    Compared::Missing(uids, more) => {
                        missing = uids;
                        left |= more;
                    }
                    Compared::MuchGone(gone) => return Ok((Err(gone), false)),
                }
            }
            let mod_sequence = mod_sequence.filter(|_| !left);
            let mut tells = tx.total_changes() != changes;
            tells |= repo::folders::set_uid_state(&tx, folder_id, before.uidvalidity, uid_next)?;
            // What is missing has to come before the counts can stand.
            let mut counted = false;
            if let Some(now) = counts.filter(|_| missing.is_empty()) {
                counted = repo::folders::set_server_counts(
                    &tx,
                    folder_id,
                    Some(i64::from(now.messages)),
                    now.unseen.map(i64::from),
                    mod_sequence,
                )?;
                tells |= counted;
            }
            tx.commit()?;
            let stored = (threads, missing, counted, row.backfill_done, mod_sequence);
            Ok((Ok(stored), tells))
        })
        .await?;
    let (thread_ids, missing, counted, backfill_done, mod_sequence) = match compared {
        Ok(stored) => stored,
        Err(gone) => {
            remove_in_portions(ctx, folder, gone).await?;
            return Ok(false);
        }
    };
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    if counted {
        ctx.bus
            .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
    }
    if !missing.is_empty() {
        fetch_missing(ctx, config, session, folder, &missing).await?;
        if let Some(now) = check.reported {
            note_counts(ctx, folder, now, mod_sequence).await?;
        }
    }
    if let Some(baseline) = baseline.as_mut() {
        baseline.removals_due = false;
    }
    if !backfill_done {
        let _ = hist_tx.try_send(());
    }
    Ok(true)
}

/// Stores what the server counted in a folder that a sync brought up to date,
/// with the mod-sequence that stands for it, if one does.
async fn note_counts(
    ctx: &SyncCtx,
    folder: &Folder,
    now: imap::MailboxStatus,
    mod_sequence: Option<i64>,
) -> Result<()> {
    let folder_id = folder.id;
    let changed = ctx
        .db
        .write_telling(move |conn| {
            let changed = repo::folders::set_server_counts(
                conn,
                folder_id,
                Some(i64::from(now.messages)),
                now.unseen.map(i64::from),
                mod_sequence,
            )?;
            Ok((changed, changed))
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::ServerOnlyUnreadChanged {
            account_id: folder.account_id,
        });
    }
    Ok(())
}

async fn sync_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    check: FolderCheck,
    hist_tx: &mpsc::Sender<()>,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<bool> {
    let selected = imap::select(session, &folder.path).await?;
    sync_selected(
        ctx,
        config,
        session,
        folder,
        selected,
        None,
        check,
        hist_tx,
        inbox_baseline,
    )
    .await
}

/// [`sync_folder`] once the folder is selected, as `selected` says, with what
/// the scan for new mail `brought` if it ran already.
#[allow(clippy::too_many_arguments)]
async fn sync_selected(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    selected: imap::SelectedFolder,
    brought: Option<Brought>,
    mut check: FolderCheck,
    hist_tx: &mpsc::Sender<()>,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<bool> {
    let is_inbox = folder.role.as_deref() == Some(roles::INBOX);
    if brought.is_none()
        && nothing_came(folder, &selected, &check)
        && compare_folder(
            ctx,
            config,
            session,
            folder,
            &selected,
            &check,
            hist_tx,
            inbox_baseline,
        )
        .await?
    {
        return Ok(false);
    }
    // A report from before the server renumbered the folder describes other
    // messages.
    if check
        .reported
        .is_some_and(|now| now.uid_validity.map(i64::from) != selected.uid_validity)
    {
        check.reported = None;
    }

    // The UIDVALIDITY that is stored now counts, not the one that `folder` was
    // read with: a move into a folder that was never read stores one.
    let (renumbered, fresh_folder) = {
        let (fid, uv, un) = (folder.id, selected.uid_validity, selected.uid_next);
        ctx.db
            .write_telling(move |conn| {
                let tx = conn.transaction()?;
                let stored = repo::folders::get(&tx, fid)?.and_then(|folder| folder.uidvalidity);
                let renumbered = stored.is_some() && uv.is_some() && stored != uv;
                if renumbered {
                    repo::folders::reset_uid_mappings(&tx, fid)?;
                }
                let changed = repo::folders::set_uid_state(&tx, fid, uv, un)?;
                let fresh = repo::folders::get(&tx, fid)?;
                tx.commit()?;
                Ok(((renumbered, fresh), renumbered || changed))
            })
            .await?
    };
    if renumbered {
        tracing::warn!(folder = %folder.path, "UIDVALIDITY changed; uid map reset");
        if is_inbox {
            *inbox_baseline = None;
        }
        // The old counts described the old numbering.
        check.known = None;
    }

    let fresh_folder = fresh_folder.ok_or_else(|| CoreError::NotFound("folder".into()))?;

    let initialize_inbox_baseline = is_inbox
        && inbox_baseline
            .as_ref()
            .is_none_or(|b| b.uid_validity != selected.uid_validity);
    let initialize_history = fresh_folder.backfill_cursor.is_none();
    let mailbox_high = if initialize_inbox_baseline || initialize_history {
        Some(mailbox_highest_uid(session, &selected).await?)
    } else {
        None
    };
    if initialize_inbox_baseline {
        *inbox_baseline = Some(InboxBaseline::above(
            mailbox_high.unwrap_or(0),
            selected.uid_validity,
        ));
    }
    if is_inbox && let Some(baseline) = inbox_baseline.as_mut() {
        baseline.messages = Some(selected.exists);
    }

    let mut forward_remaining = false;
    let mut compared = false;
    if initialize_history {
        // Snapshot the server high-water immediately. The dedicated history
        // worker then walks downward from that point, while this actor owns all
        // later UIDs. This avoids a long initial backfill swallowing genuinely
        // live mail or leaving a gap above a date-filtered search result.
        let live_high = mailbox_high.unwrap_or(0);
        let history_cursor = live_high.saturating_add(1).max(1);
        let fid = fresh_folder.id;
        ctx.db
            .write(move |conn| {
                repo::folders::set_last_seen_uid(conn, fid, i64::from(live_high))?;
                repo::folders::set_backfill(
                    conn,
                    fid,
                    Some(i64::from(history_cursor)),
                    live_high == 0,
                )
            })
            .await?;
        let _ = hist_tx.try_send(());
    } else {
        let brought = match brought {
            Some(brought) => brought,
            None => {
                bring_new_mail(
                    ctx,
                    config,
                    session,
                    &fresh_folder,
                    &selected,
                    inbox_baseline,
                )
                .await?
            }
        };
        forward_remaining = brought.more;
        let (flags, mut removals) =
            check.reconcile(brought.count, brought.unseen, !forward_remaining);
        let since = check.since().filter(|_| flags);
        let changed = match since {
            // What came just now has its flags from after the report.
            Some(since) => fetch_changed_flags(ctx, session, folder, since).await?,
            None => None,
        };
        removals |= since.is_some() && changed.is_none();
        // The scan first sees all the mail that came back under a new UID,
        // over several cycles when it is a lot.
        if is_inbox && let Some(baseline) = inbox_baseline.as_mut() {
            removals |= baseline.removals_due;
            baseline.removals_due = removals;
            removals &= !forward_remaining;
        }
        compared = (since.is_some() || (flags && removals)) && fresh_folder.backfill_done;
        if let Some((stored, rest)) = changed {
            let kept = keep_flags(ctx, folder, rest).await?;
            compared &= !stored.left && !kept.left;
            removals |= stored.search || kept.search;
        } else if flags {
            compared &= reconcile_flags(ctx, session, &fresh_folder).await?;
        }
        if removals {
            compared &= reconcile_mailbox(ctx, config, session, &fresh_folder).await?;
            if is_inbox && let Some(baseline) = inbox_baseline.as_mut() {
                baseline.removals_due = false;
            }
        }
        // Historical backfill (extending the window downward) also runs on the
        // history connection; just make sure it's awake.
        if !fresh_folder.backfill_done {
            let _ = hist_tx.try_send(());
        }
    }
    // The server's counts become the folder's baseline once the sync has
    // caught up with them, so a later cycle can tell they have not changed.
    if let Some(now) = check.reported.filter(|_| !forward_remaining) {
        note_counts(ctx, folder, now, check.mod_sequence(compared)).await?;
    }
    Ok(forward_remaining)
}

/// What the scan of a folder for new mail brought.
#[derive(Clone, Copy, Debug, Default)]
struct Brought {
    count: u32,
    /// How many of them are unread.
    unseen: u32,
    /// Whether more is left, for the next cycle.
    more: bool,
}

/// Fetches the mail that came to `folder`, which is open as `selected` says,
/// since the newest that sync saw in it.
async fn bring_new_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    selected: &imap::SelectedFolder,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<Brought> {
    let account_id = config.id;
    let is_inbox = folder.role.as_deref() == Some(roles::INBOX);
    // When SELECT indicates possible arrivals or omits UIDNEXT, SEARCH is
    // authoritative for the live UIDs. Fetch exact UIDs so sparse UID
    // spaces do not cause empty numeric scan cycles. A few that can exist by
    // UIDNEXT are asked for as they are, which saves a trip to the server.
    let last_seen = u32::try_from(folder.last_seen_uid.max(0)).unwrap_or(u32::MAX);
    let selected_high = selected_highest_uid(selected);
    let (new_uids, listed) = match selected_high {
        Some(high) if high <= last_seen => (Vec::new(), true),
        Some(high) if high - last_seen <= UNSEARCHED_MOST => {
            ((last_seen + 1..=high).collect(), false)
        }
        _ => (imap::uid_search_after(session, last_seen).await?, true),
    };
    // Those that came since the SELECT aren't in its count.
    if is_inbox
        && let Some(high) = selected_high
        && let Some(messages) = inbox_baseline
            .as_mut()
            .and_then(|baseline| baseline.messages.as_mut())
    {
        let since = new_uids.iter().filter(|uid| **uid > high).count();
        *messages = messages.saturating_add(u32::try_from(since).unwrap_or(u32::MAX));
    }
    let mut brought = Brought::default();
    // One search serves for as much of the mail as fits in a slice. The
    // next cycle goes on from there, so that the account's other folders
    // and the user's changes have their turn.
    let ends = std::time::Instant::now() + crate::queue::MAX_SLICE_DURATION;
    let mut scanned_through = last_seen;
    for uids in new_uids.chunks(HEADER_CHUNK) {
        if scanned_through > last_seen && std::time::Instant::now() >= ends {
            brought.more = true;
            break;
        }
        let after = scanned_through;
        scanned_through = uids[uids.len() - 1];
        // New Inbox mail brings the headers rules test (#238).
        let rule_headers = if is_inbox {
            ctx.db
                .read(move |conn| crate::rules::header_names(conn, account_id))
                .await?
        } else {
            Vec::new()
        };
        let notify_min_uid = if is_inbox {
            inbox_baseline.as_ref().map(|b| b.first_live_uid)
        } else {
            None
        };
        let ListedHeaders { headers, closed } = fetch_listed_headers(
            ctx,
            session,
            folder,
            uids,
            listed,
            &rule_headers,
            notify_min_uid,
        )
        .await?;
        // A SEARCH leaves out what is marked as deleted.
        let new: Vec<FetchedHeader> = headers
            .into_iter()
            .filter(|h| h.uid > after && h.uid <= scanned_through)
            .filter(|h| listed || !h.flags.deleted)
            .collect();
        brought.count += u32::try_from(new.len()).unwrap_or(u32::MAX);
        brought.unseen +=
            u32::try_from(new.iter().filter(|h| !h.flags.seen).count()).unwrap_or(u32::MAX);
        let open = closed.is_none().then(|| OpenFolder {
            name: folder.path.clone(),
            uid_validity: selected.uid_validity,
            uid_next: None,
        });
        store_new_mail(ctx, config, session, folder, open, new, notify_min_uid).await?;
        // The exact UID batch was scanned successfully. Advance even when
        // messages disappeared between SEARCH and FETCH, or every row was
        // already present; parse failures and the messages a cut-short
        // FETCH left out are persisted for retry.
        let fid = folder.id;
        ctx.db
            .write(move |conn| {
                repo::folders::set_last_seen_uid(conn, fid, i64::from(scanned_through))
            })
            .await?;
        if let Some(closed) = closed {
            return Err(closed);
        }
    }
    if new_uids.is_empty()
        && let Some(selected_high) = selected_high
        && selected_high > last_seen
    {
        // UIDNEXT can advance across expunged gaps. Once SEARCH confirms
        // there are no live messages in the gap, skip it permanently.
        let fid = folder.id;
        ctx.db
            .write(move |conn| {
                repo::folders::set_last_seen_uid(conn, fid, i64::from(selected_high))
            })
            .await?;
    }
    if brought.count > 0 && !brought.more {
        fetch_new_texts(ctx, config, session, folder, last_seen).await?;
    }
    Ok(brought)
}

/// Stores the headers of `new` mail in `folder` and tells of it. Then come the
/// texts that rules wait for, unless the connection is gone: `open` is the
/// folder that is open.
async fn store_new_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    open: Option<OpenFolder>,
    new: Vec<FetchedHeader>,
    notify_min_uid: Option<u32>,
) -> Result<()> {
    let account_id = config.id;
    let is_inbox = folder.role.as_deref() == Some(roles::INBOX);
    if new.is_empty() {
        return Ok(());
    }
    tracing::info!(
        account_id,
        folder = %folder.path,
        count = new.len(),
        "receive: new mail on server",
    );
    let (thread_ids, fresh) = store_headers(
        ctx,
        config,
        folder,
        new,
        notify_min_uid,
        NewHeaders::Arrived,
    )
    .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    // MailNew wakes the notification dispatcher, so it only fires
    // for threads that queued a notification: genuinely fresh
    // arrivals that are unread, incoming, recent, and past the
    // launch catch-up. New-to-the-folder UIDs that are our own
    // sends, already read on another device, or moved back into the
    // inbox (unarchive / unsnooze) refresh the list via MailUpdated
    // above but stay silent.
    if is_inbox && !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh,
        });
    }
    if is_inbox && open.is_some() {
        fetch_waiting_bodies(ctx, config, session, folder, open).await?;
    }
    Ok(())
}

/// Fetches the mail that came to the Inbox while it stayed `open`, without
/// opening it anew: how many messages came is known, and that their UIDs are
/// above those that sync saw. Returns `None`, with nothing stored, unless the
/// server sends as many.
async fn bring_told_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    inbox: &Folder,
    open: OpenInbox,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<Option<InboxFirst>> {
    let last_seen = u32::try_from(inbox.last_seen_uid.max(0)).unwrap_or(u32::MAX);
    let Some(baseline) = inbox_baseline
        .as_mut()
        .filter(|kept| kept.uid_validity.is_some() && kept.uid_validity == inbox.uidvalidity)
        .filter(|_| open.came <= UNSEARCHED_MOST && last_seen < u32::MAX)
    else {
        return Ok(None);
    };
    let account_id = config.id;
    let rule_headers = ctx
        .db
        .read(move |conn| crate::rules::header_names(conn, account_id))
        .await?;
    let mut new = Vec::new();
    let set = format!("{}:*", last_seen + 1);
    match imap::fetch_headers_into(session, &set, &rule_headers, &mut new).await? {
        imap::FetchEnd::Done => {}
        // The next connection knows which messages it asks for, so that it
        // gets past one the server can't read.
        imap::FetchEnd::Closed(reply) => return Err(imap::closed_during_fetch(&reply)),
        imap::FetchEnd::Refused(_) => return Ok(None),
    }
    // Without any that new, the server sends the newest one.
    new.retain(|header| header.uid > last_seen);
    new.sort_by_key(|header| header.uid);
    new.dedup_by_key(|header| header.uid);
    let sent = u32::try_from(new.len()).unwrap_or(u32::MAX);
    let Some(high) = new.last().map(|header| header.uid) else {
        return Ok(None);
    };
    if sent < open.came {
        return Ok(None);
    }
    // More can have come since.
    let messages = open.messages.saturating_add(sent - open.came);
    baseline.messages = Some(messages);
    let (uid_validity, notify_min_uid) = (baseline.uid_validity, Some(baseline.first_live_uid));
    new.retain(|header| !header.flags.deleted);
    let brought = Brought {
        count: u32::try_from(new.len()).unwrap_or(u32::MAX),
        unseen: u32::try_from(new.iter().filter(|header| !header.flags.seen).count())
            .unwrap_or(u32::MAX),
        more: false,
    };
    let selected = imap::SelectedFolder {
        uid_validity,
        uid_next: Some(i64::from(high) + 1),
        exists: messages,
        creates_keywords: false,
        permanent_keywords: Vec::new(),
    };
    let here = Some(OpenFolder {
        name: inbox.path.clone(),
        uid_validity,
        uid_next: None,
    });
    store_new_mail(ctx, config, session, inbox, here, new, notify_min_uid).await?;
    let folder_id = inbox.id;
    ctx.db
        .write(move |conn| repo::folders::set_last_seen_uid(conn, folder_id, i64::from(high)))
        .await?;
    if brought.count > 0 {
        fetch_new_texts(ctx, config, session, inbox, last_seen).await?;
    }
    Ok(Some(InboxFirst {
        selected,
        brought: Some(brought),
    }))
}

/// How a cycle that begins with the Inbox found it.
struct InboxFirst {
    /// The Inbox is open still, and nothing else has been since.
    selected: imap::SelectedFolder,
    /// What came to it, if that was looked for already.
    brought: Option<Brought>,
}

/// Opens the Inbox and fetches the mail that came to it, before the cycle asks
/// for anything else. How the rest of it compares with the server waits for
/// the server's report, which has to be newer than what was fetched.
///
/// That takes an Inbox whose older mail is here or on its way, under the same
/// numbers. Without UIDNEXT too it is synced after the report. One that is
/// `open` since the wait isn't opened again if the server sends all that came.
async fn begin_with_inbox(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    inbox: &Folder,
    open: Option<OpenInbox>,
    inbox_baseline: &mut Option<InboxBaseline>,
) -> Result<InboxFirst> {
    if let Some(open) = open
        && let Some(first) =
            bring_told_mail(ctx, config, session, inbox, open, inbox_baseline).await?
    {
        return Ok(first);
    }
    let mut selected = imap::select(session, &inbox.path).await?;
    let mut brought = None;
    if inbox.backfill_cursor.is_some()
        && inbox.uidvalidity.is_some()
        && inbox.uidvalidity == selected.uid_validity
        && let Some(high) = selected_highest_uid(&selected)
        && i64::from(high) > inbox.last_seen_uid
    {
        if inbox_baseline.is_none_or(|kept| kept.uid_validity != selected.uid_validity) {
            *inbox_baseline = Some(InboxBaseline::above(high, selected.uid_validity));
        }
        if let Some(baseline) = inbox_baseline {
            baseline.messages = Some(selected.exists);
        }
        brought =
            Some(bring_new_mail(ctx, config, session, inbox, &selected, inbox_baseline).await?);
        // With what came since the SELECT.
        if let Some(messages) = inbox_baseline.and_then(|baseline| baseline.messages) {
            selected.exists = messages;
        }
    }
    Ok(InboxFirst { selected, brought })
}

/// Select the Inbox to wait for new mail in it, and see whether it is still as
/// its last sync left it, with `messages` in it: the cycle may have been in
/// other folders for a while since. Returns the difference that calls for
/// another sync, if any, and what the server says unasked from here on.
///
/// What came in shows in UIDNEXT, which rises with each new message (RFC 9051
/// section 2.3.1.1). It may be left out, and it says nothing of whether the
/// message is still there, so SEARCH decides. That one was removed shows in
/// EXISTS, as SELECT reports it, with what came in taken off. UIDVALIDITY
/// tells whether the UIDs are still the same. HIGHESTMODSEQ isn't looked at:
/// not every server has it, and it rises with every flag too, also with the
/// app's own changes (RFC 7162 section 3.1.2).
///
/// A sync that leaves the very difference it was made for, `synced_for`,
/// can't settle it, and isn't made again. The Inbox stays open, as the last
/// part returned says.
async fn before_waiting(
    session: &mut Session,
    inbox: &Folder,
    messages: Option<u32>,
    synced_for: Option<Difference>,
) -> Result<(Option<Difference>, imap::Unasked, imap::SelectedFolder)> {
    let selected = imap::select(session, &inbox.path).await?;
    let mut unasked = imap::Unasked::since(session, &selected);
    let renumbered = matches!(
        (inbox.uidvalidity, selected.uid_validity),
        (Some(stored), Some(remote)) if stored != remote
    );
    let last_seen = u32::try_from(inbox.last_seen_uid.max(0)).unwrap_or(u32::MAX);
    let high = selected_highest_uid(&selected);
    let new = if !renumbered && selected.exists > 0 && high.is_none_or(|high| high > last_seen) {
        match imap::uid_search_after_noting(session, last_seen, &mut unasked).await {
            // The next check asks again.
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(%reply, "search before the wait refused");
                Vec::new()
            }
            found => found?,
        }
    } else {
        Vec::new()
    };
    let arrived = new
        .iter()
        .filter(|uid| high.is_none_or(|high| **uid <= high))
        .count();
    if !renumbered
        && let Some(messages) = messages
        && u64::from(selected.exists) < u64::from(messages) + arrived as u64
    {
        unasked.removals = true;
    }
    let difference = Difference {
        newest: new.last().copied().unwrap_or(0),
        messages: unasked.messages,
    };
    let differs = renumbered || !new.is_empty() || unasked.change().is_some();
    let settled = synced_for == Some(difference);
    if settled || synced_for.is_some_and(|before| before.newest == 0) {
        unasked.synced_for = synced_for.map(|before| before.messages);
    }
    let difference = (differs && !settled).then_some(difference);
    Ok((difference, unasked, selected))
}

fn selected_highest_uid(selected: &imap::SelectedFolder) -> Option<u32> {
    let uid_next = u32::try_from(selected.uid_next?).ok()?;
    let high = uid_next.checked_sub(1)?;
    // With unique positive UIDs, a valid high watermark cannot be below the
    // number of live messages. Treat inconsistent server metadata like an
    // omitted UIDNEXT and fall back to SEARCH.
    (high >= selected.exists).then_some(high)
}

async fn mailbox_highest_uid(
    session: &mut Session,
    selected: &imap::SelectedFolder,
) -> Result<u32> {
    if selected.exists == 0 {
        return Ok(0);
    }
    if let Some(high) = selected_highest_uid(selected) {
        return Ok(high);
    }
    let high = imap::uid_search_all(session)
        .await?
        .into_iter()
        .max()
        .ok_or_else(|| {
            CoreError::Imap(format!(
                "mailbox reported {} messages but UID SEARCH returned none",
                selected.exists
            ))
        })?;
    if high < selected.exists {
        return Err(CoreError::Imap(format!(
            "mailbox reported {} messages but highest UID was {high}",
            selected.exists
        )));
    }
    Ok(high)
}

/// Dedicated header-backfill connection. Performs first-time folder backfills
/// and extends the historical window on its own IMAP session, so the sync
/// actor's cycles stay short (actions, new-mail checks, reconciliation) and it
/// can sit in IDLE - new mail keeps landing within seconds even while months
/// of history are downloading. Woken by the actor's nudges, by a write to the
/// store once nothing was left ([`Rest`]), or a backstop tick; exits when the
/// account handle is dropped.
async fn run_history_backfill(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<()>,
    pool_tx: mpsc::Sender<()>,
    mut settings_rx: watch::Receiver<crate::models::AccountSettings>,
) {
    let account_id = config.id;
    let mut session: Option<Session> = None;
    let mut writes = ctx.db.writes();
    let mut rest = Rest::Minute;
    loop {
        if !rest.over(&mut rx, &mut settings_rx, &mut writes).await {
            return; // channel closed: account removed / shutdown
        }
        rest = Rest::Minute;
        while rx.try_recv().is_ok() {} // coalesce piled-up nudges

        // While the server asks to wait, or refused the account's sign-in,
        // older mail waits too.
        let pace = ctx.pace.account(account_id);
        if pace.paused().is_some() || pace.waits_to_sign_in() {
            continue;
        }
        // Accounts take turns downloading older mail, on one of the
        // account's background connections.
        let turn = pace.history().await;

        // Work passes: each pass advances every folder that still needs
        // headers by one step - a full (resumable) initial backfill, or one
        // HISTORY_CHUNK extension - until nothing is left or the connection
        // breaks. One step per pass keeps folders progressing evenly.
        // Folders the server turns down wait for the next tick.
        let mut refused = HashSet::new();
        // Held from the first step until the turn is over.
        let mut bulk_writes = None;
        'work: loop {
            if settings_rx.has_changed().unwrap_or(true) {
                break 'work;
            }
            // Older mail waits for an unmetered connection, when the device
            // chose so (#253).
            if ctx.metered.downloads_wait() {
                break 'work;
            }
            writes.mark_unchanged();
            let mut progressed = match retry_one_header_failure(&ctx, &config, &mut session).await {
                Ok(progressed) => progressed,
                Err(e) => {
                    tracing::warn!(account_id, error = %e, "header retry failed; reconnecting");
                    note_limit(&ctx, account_id, &e);
                    if let Some(s) = session.take() {
                        imap::logout(s).await;
                    }
                    break 'work;
                }
            };
            // Read before the folders, which a change of the mail history
            // reopens.
            let settings = current_settings(&ctx, account_id, &mut settings_rx).await;
            let folders = match ctx
                .db
                .read(move |conn| repo::folders::list(conn, Some(account_id)))
                .await
            {
                Ok(f) => f,
                Err(_) => break,
            };
            // Folders this device leaves out of its sync stay as they are
            // (#253).
            let mut ordered: Vec<&Folder> = folders
                .iter()
                .filter(|folder| {
                    folder.selectable && repo::folders::syncs(folder, &settings.unsynced_folders)
                })
                .collect();
            ordered.sort_by_key(|f| match f.role.as_deref() {
                Some(roles::INBOX) => 0,
                Some(roles::SENT) => 1,
                Some(roles::DRAFTS) => 2,
                Some(roles::ARCHIVE) => 3,
                _ => 4,
            });

            let mut all_here = true;
            for folder in ordered {
                if folder.role.as_deref() == Some(roles::ALL)
                    || (folder.backfill_cursor.is_some() && folder.backfill_done)
                {
                    continue;
                }
                all_here = false;
                if refused.contains(&folder.id) {
                    continue;
                }
                if session.is_none() {
                    match connect_for_history(&ctx, &config).await {
                        Ok(s) => session = Some(s),
                        Err(e) => {
                            tracing::warn!(account_id, error = %e, "history backfill: connect failed");
                            note_limit(&ctx, account_id, &e);
                            break 'work; // retry on the next nudge/tick
                        }
                    }
                }
                let Some(s) = session.as_mut() else {
                    break 'work;
                };
                bulk_writes.get_or_insert_with(|| ctx.db.bulk_writes());
                ctx.db.bulk_turn().await;
                let step = async {
                    imap::select(s, &folder.path).await?;
                    // Re-read: the sync actor may have advanced this folder.
                    let fid = folder.id;
                    let fresh = ctx
                        .db
                        .read(move |conn| repo::folders::get(conn, fid))
                        .await?
                        .ok_or_else(|| CoreError::NotFound("folder".into()))?;
                    if fresh.backfill_cursor.is_none() || fresh.backfill_done {
                        return Ok::<bool, CoreError>(false);
                    }
                    match settings.mail_history {
                        crate::models::MailHistory::All => {
                            extend_history(&ctx, &config, s, &fresh).await?;
                        }
                        mail_history => {
                            bounded_history_backfill(&ctx, &config, s, &fresh, mail_history)
                                .await?;
                        }
                    }
                    Ok::<bool, CoreError>(true)
                }
                .await;
                match step {
                    Ok(did_step) => {
                        progressed |= did_step;
                        // New headers mean new missing bodies.
                        if did_step {
                            let _ = pool_tx.try_send(());
                        }
                    }
                    // This folder alone is turned down, such as one renamed
                    // or deleted on the server; the main actor reads the
                    // folder list again. The connection serves the rest.
                    Err(CoreError::ImapRefused(reply)) => {
                        tracing::warn!(
                            account_id,
                            folder = %folder.path,
                            %reply,
                            "history backfill: folder refused"
                        );
                        refused.insert(folder.id);
                    }
                    Err(e) => {
                        tracing::warn!(
                            account_id,
                            folder = %folder.path,
                            error = %e,
                            "history backfill: step failed; dropping session",
                        );
                        note_limit(&ctx, account_id, &e);
                        if let Some(s) = session.take() {
                            imap::logout(s).await;
                        }
                        break 'work; // retry on the next nudge/tick
                    }
                }
                if settings_rx.has_changed().unwrap_or(true) {
                    break 'work;
                }
            }
            if !progressed {
                // Fully caught up. Don't hold an idle connection open between
                // ticks - servers reap them and the next step would fail.
                let left = ctx
                    .db
                    .read(move |conn| {
                        let unlinked = repo::messages::oldest_relink_pending(conn, account_id)?;
                        let retry_at = repo::sync_failures::next_header_retry(conn, account_id)?;
                        Ok((unlinked, retry_at))
                    })
                    .await;
                if let Ok((None, retry_at)) = left {
                    if all_here {
                        rest = Rest::UntilChanged { retry_at };
                    }
                    break;
                }
                let unsynced = &settings.unsynced_folders;
                if let Err(e) = settle_unlinked_mail(&ctx, &config, &mut session, unsynced).await {
                    tracing::warn!(account_id, error = %e, "could not settle mail without a UID; retrying later");
                    note_limit(&ctx, account_id, &e);
                }
                break;
            }
        }
        // The connection goes with the turn, so other accounts get theirs.
        if let Some(s) = session.take() {
            imap::logout(s).await;
        }
        drop(bulk_writes);
        drop(turn);
    }
}

/// Settles mail that lost its UIDs to a server change, a recreated mailbox or
/// a folder the server no longer lists, once every folder has its history.
/// Each folder's mail since the oldest waiting message is matched by
/// Message-ID first, so mail outside the history is found too, and whatever
/// still waits is no longer on the server.
/// `unsynced` names the folders this device leaves out of its sync (#253),
/// whose history isn't waited for, though they're searched.
async fn settle_unlinked_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    unsynced: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let account_id = config.id;
    let Some(oldest) = ctx
        .db
        .read(move |conn| repo::messages::oldest_relink_pending(conn, account_id))
        .await?
    else {
        return Ok(());
    };
    let folders = ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await?;
    let synced = folders
        .iter()
        .filter(|folder| folder.selectable && folder.role.as_deref() != Some(roles::ALL))
        .collect::<Vec<_>>();
    // Until the server's folders are known, such as right after a switch from
    // JMAP, nothing could have been matched.
    if !synced
        .iter()
        .any(|folder| folder.role.as_deref() == Some(roles::INBOX))
        || synced.iter().any(|folder| {
            repo::folders::syncs(folder, unsynced)
                && (folder.backfill_cursor.is_none() || !folder.backfill_done)
        })
    {
        return Ok(());
    }
    // A day's margin covers servers recording slightly different times.
    let since = chrono::DateTime::from_timestamp_millis(oldest.saturating_sub(24 * 60 * 60 * 1000))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
        .date_naive();
    for folder in synced {
        relink_waiting_mail(ctx, config, session, folder, since).await?;
    }
    // Most of it goes in jobs of its own, as in `remove_in_portions`.
    let mut waiting = ctx
        .db
        .read(move |conn| repo::messages::unrelinked_imap_mail(conn, account_id))
        .await?;
    waiting.truncate(waiting.len().saturating_sub(GONE_CHUNK));
    let bulk = (!waiting.is_empty()).then(|| ctx.db.bulk_writes());
    for chunk in waiting.chunks(GONE_CHUNK) {
        ctx.db.bulk_turn().await;
        let chunk = chunk.to_vec();
        let dropped = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let dropped = repo::messages::drop_unrelinked_of(&tx, account_id, &chunk)?;
            tx.commit()?;
            Ok(dropped)
        });
        let (thread_ids, stale_paths) = dropped.await?;
        mail_dropped(ctx, thread_ids, stale_paths).await;
    }
    drop(bulk);
    let (thread_ids, stale_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let dropped = repo::messages::drop_unrelinked_imap_mail(&tx, account_id)?;
            tx.commit()?;
            Ok(dropped)
        })
        .await?;
    mail_dropped(ctx, thread_ids, stale_paths).await;
    Ok(())
}

/// Removes the files of dropped mail and tells of its conversations.
async fn mail_dropped(ctx: &SyncCtx, thread_ids: Vec<i64>, stale_paths: Vec<String>) {
    for path in stale_paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
}

/// Links waiting messages to the folder's mail received since `since` that
/// no local message stands for, without storing the rest.
async fn relink_waiting_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    folder: &Folder,
    since: chrono::NaiveDate,
) -> Result<()> {
    if session.is_none() {
        *session = Some(connect_for_history(ctx, config).await?);
    }
    let Some(s) = session.as_mut() else {
        return Ok(());
    };
    imap::select(s, &folder.path).await?;
    let uids = imap::uid_search_since(s, since).await?;
    let folder_id = folder.id;
    let linked: std::collections::HashSet<i64> = ctx
        .db
        .read(move |conn| repo::messages::uids_in_folder(conn, folder_id))
        .await?
        .into_iter()
        .map(|(_, uid)| uid)
        .collect();
    let older = uids
        .into_iter()
        .filter(|uid| !linked.contains(&i64::from(*uid)))
        .collect::<Vec<_>>();
    for chunk in older.chunks(HEADER_CHUNK) {
        let headers = imap::fetch_headers(s, &imap::uid_set(chunk)).await?;
        let (thread_ids, _) =
            store_headers(ctx, config, folder, headers, None, NewHeaders::Skip).await?;
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }
    Ok(())
}

/// Headers a FETCH of listed UIDs brought back.
struct ListedHeaders {
    headers: Vec<FetchedHeader>,
    /// The server closed the session partway. The caller stores the headers
    /// and moves its cursor, then ends its work with this error to connect
    /// again.
    closed: Option<CoreError>,
}

/// The headers of `uids`, which a SEARCH just listed in `folder`. When the
/// server cuts the FETCH short, by turning it down or closing the session
/// partway, the headers it sent are kept and the UIDs it left out go to the
/// failure ledger, which tries each again by itself. One message the server
/// can't read then holds up neither the rest nor the folder's cursor, and
/// none is taken for gone (#968). A reply that asks to wait stays an error,
/// for the account to wait with the whole batch.
///
/// If they aren't `listed`, they are all those that can exist from the first to
/// the last. Then a SEARCH says which of the ones left out do. After a closed
/// session it can't, and the ledger lets go of those that don't exist.
///
/// `notify_min_uid` is the Inbox scan's (see [`store_headers`]). The ledger
/// keeps it with the messages left out, so fetching them again sorts and
/// notifies them as the scan would have done (#995).
async fn fetch_listed_headers(
    ctx: &SyncCtx,
    session: &mut Session,
    folder: &Folder,
    uids: &[u32],
    listed: bool,
    extra: &[String],
    notify_min_uid: Option<u32>,
) -> Result<ListedHeaders> {
    let mut headers = Vec::new();
    if uids.is_empty() {
        return Ok(ListedHeaders {
            headers,
            closed: None,
        });
    }
    let end = imap::fetch_headers_into(session, &imap::uid_set(uids), extra, &mut headers).await?;
    let (reply, closed) = match end {
        imap::FetchEnd::Done => {
            return Ok(ListedHeaders {
                headers,
                closed: None,
            });
        }
        imap::FetchEnd::Refused(reply) => (reply, None),
        imap::FetchEnd::Closed(reply) => {
            let closed = imap::closed_during_fetch(&reply);
            (reply, Some(closed))
        }
    };
    let sent: HashSet<u32> = headers.iter().map(|header| header.uid).collect();
    let mut left_out: Vec<u32> = uids
        .iter()
        .copied()
        .filter(|uid| !sent.contains(uid))
        .collect();
    if !listed
        && closed.is_none()
        && let (Some(&first), Some(&last)) = (left_out.first(), left_out.last())
    {
        let exist = imap::uid_search_between(session, first, last).await?;
        left_out.retain(|uid| exist.contains(uid));
    }
    tracing::warn!(
        account_id = folder.account_id,
        folder = %folder.path,
        left_out = left_out.len(),
        %reply,
        "server cut a header FETCH short; the messages it left out wait to be tried alone",
    );
    let folder_id = folder.id;
    let retry_at = now_ms() + 60_000;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            for uid in left_out {
                repo::sync_failures::record_header(
                    &tx,
                    folder_id,
                    i64::from(uid),
                    Some(retry_at),
                    &reply,
                    notify_min_uid.map(i64::from),
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(ListedHeaders { headers, closed })
}

/// Retry one header that was fetched successfully but could not be parsed or
/// persisted, or that the server left out of a FETCH it cut short. The
/// forward scan watermark is allowed to advance because this durable ledger
/// keeps the UID independently retryable. New Inbox mail the scan left here
/// is sorted by the rules and may notify, as the scan would have done (#995).
/// Each check fetches that mail too, so it doesn't wait for this worker
/// (see [`retry_new_mail`]).
async fn retry_one_header_failure(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
) -> Result<bool> {
    let account_id = config.id;
    let failure = ctx
        .db
        .read(move |conn| {
            Ok(
                repo::sync_failures::due_headers(conn, account_id, now_ms(), 1)?
                    .into_iter()
                    .next(),
            )
        })
        .await?;
    let Some(failure) = failure else {
        return Ok(false);
    };
    let folder_id = failure
        .folder_id
        .ok_or_else(|| CoreError::Other("header retry missing folder".into()))?;
    let uid = failure
        .uid
        .ok_or_else(|| CoreError::Other("header retry missing UID".into()))?;
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
    if !folder.selectable {
        ctx.db
            .write(move |conn| {
                repo::sync_failures::clear_header(conn, folder_id, uid)?;
                Ok(())
            })
            .await?;
        return Ok(true);
    }
    // New Inbox mail comes with the headers the rules test, as from the scan.
    let kept_notify_min_uid = failure.notify_min_uid;
    let rule_headers = if kept_notify_min_uid.is_some() {
        ctx.db
            .read(move |conn| crate::rules::header_names(conn, account_id))
            .await?
    } else {
        Vec::new()
    };
    if session.is_none() {
        *session = Some(connect_for_history(ctx, config).await?);
    }
    let s = session
        .as_mut()
        .ok_or_else(|| CoreError::Other("header retry lost its IMAP session".into()))?;
    let fetched = async {
        imap::select(s, &folder.path).await?;
        imap::fetch_headers_with(s, &uid.to_string(), &rule_headers).await
    }
    .await;
    // A rule on the body holds the message until its body comes, which the
    // scan fetches straight after storing new mail.
    if store_retried_header(ctx, config, &folder, uid, kept_notify_min_uid, fetched).await?
        && kept_notify_min_uid.is_some()
    {
        fetch_waiting_bodies(ctx, config, s, &folder, None).await?;
    }
    Ok(true)
}

/// Fetch again on this connection, once due, the new mail the failure
/// ledger holds for the Inbox `inbox`, as the history worker does, so it
/// waits for neither the account's turn at older mail nor an unmetered
/// network (#1080). Each message comes alone, as there, so one the server
/// can't send holds up none of the rest. Returns whether more is due than
/// one check takes.
async fn retry_new_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    inbox: &Folder,
) -> Result<bool> {
    let (account_id, folder_id) = (config.id, inbox.id);
    let mut due = ctx
        .db
        .read(move |conn| {
            repo::sync_failures::due_new_mail(
                conn,
                folder_id,
                now_ms(),
                LIVE_HEADER_TRIES,
                LIVE_HEADER_RETRIES as i64 + 1,
            )
        })
        .await?;
    if due.is_empty() {
        return Ok(false);
    }
    let more = due.len() > LIVE_HEADER_RETRIES;
    due.truncate(LIVE_HEADER_RETRIES);
    // It comes with the headers the rules test, as from the scan.
    let (folder, rule_headers) = ctx
        .db
        .read(move |conn| {
            let folder = repo::folders::get(conn, folder_id)?
                .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
            Ok((folder, crate::rules::header_names(conn, account_id)?))
        })
        .await?;
    imap::select(session, &folder.path).await?;
    let mut came = false;
    for failure in due {
        let Some(uid) = failure.uid else {
            continue;
        };
        let fetched = imap::fetch_headers_with(session, &uid.to_string(), &rule_headers).await;
        came |= store_retried_header(ctx, config, &folder, uid, failure.notify_min_uid, fetched)
            .await?;
    }
    // A rule on the body holds new mail until its body comes, which the scan
    // fetches straight after storing new mail.
    if came {
        fetch_waiting_bodies(ctx, config, session, &folder, None).await?;
    }
    Ok(more)
}

/// Take what fetching `uid` of `folder` again from the failure ledger
/// brought. The header is stored, and the rules sort it and it may notify as
/// the scan would have, by the notify point the ledger kept (#995). A FETCH
/// that failed waits its turn again. Returns whether the header came.
async fn store_retried_header(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder: &Folder,
    uid: i64,
    kept_notify_min_uid: Option<i64>,
    fetched: Result<Vec<FetchedHeader>>,
) -> Result<bool> {
    let folder_id = folder.id;
    let headers = match fetched {
        // Only the message asked for counts. The server may send changes to
        // others along with it, which the sync picks up by itself.
        Ok(headers) => headers
            .into_iter()
            .filter(|header| i64::from(header.uid) == uid)
            .collect::<Vec<_>>(),
        // Try again later, by when the folder list may no longer have a
        // folder deleted on the server. A message that makes the server close
        // the session waits its turn too, rather than coming first again and
        // holding up the rest. Only a refusal leaves the connection in step
        // for the work after it.
        Err(error) => {
            let detail = match &error {
                CoreError::ImapRefused(reply) => reply.clone(),
                error => error.to_string(),
            };
            let retry_at = now_ms() + 5 * 60_000;
            ctx.db
                .write(move |conn| {
                    repo::sync_failures::record_header(
                        conn,
                        folder_id,
                        uid,
                        Some(retry_at),
                        &detail,
                        kept_notify_min_uid,
                    )?;
                    Ok(())
                })
                .await?;
            return match error {
                CoreError::ImapRefused(_) => Ok(false),
                error => Err(error),
            };
        }
    };
    // The server completed the FETCH without the message, so it was
    // expunged and there is nothing left to retry. A refused FETCH is an
    // error above rather than an empty answer (#968).
    if headers.is_empty() {
        ctx.db
            .write(move |conn| {
                repo::sync_failures::clear_header(conn, folder_id, uid)?;
                Ok(())
            })
            .await?;
        return Ok(false);
    }
    let notify_min_uid = kept_notify_min_uid.and_then(|min_uid| u32::try_from(min_uid).ok());
    let (thread_ids, fresh) = store_headers(
        ctx,
        config,
        folder,
        headers,
        notify_min_uid,
        NewHeaders::Insert,
    )
    .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    if !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id: config.id,
            thread_ids: fresh,
        });
    }
    Ok(true)
}

/// Fetch one newest-first chunk within a bounded account history window. The
/// SEARCH is intentionally repeated between chunks: it is cheap, makes the
/// operation resumable without another cursor format, and lets a changed
/// account setting take effect after at most one FETCH batch.
async fn bounded_history_backfill(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    mail_history: crate::models::MailHistory,
) -> Result<()> {
    let account_id = config.id;
    let since = mail_history
        .cutoff_date_at(now_ms())
        .ok_or_else(|| CoreError::Other("bounded history is missing a cutoff".into()))?;
    let uids = imap::uid_search_since(session, since).await?;

    // Resume support: a previous run may have died partway (flaky server, app
    // quit) - skip UIDs whose headers already landed so a restart only fetches
    // what's missing instead of re-downloading the whole window every time.
    // UIDs the failure ledger tries again by itself count as handled, so a
    // message the server won't send isn't asked for in every chunk.
    let (existing, retried) = {
        let fid = folder.id;
        ctx.db
            .read(move |conn| {
                let existing: HashSet<i64> = repo::messages::uids_in_folder(conn, fid)?
                    .into_iter()
                    .map(|(_, uid)| uid)
                    .collect();
                Ok((existing, repo::sync_failures::header_uids(conn, fid)?))
            })
            .await?
    };
    let missing: Vec<u32> = uids
        .iter()
        .copied()
        .filter(|u| !existing.contains(&(*u as i64)) && !retried.contains(&(*u as i64)))
        .collect();
    let total = uids.len() as u64;
    let start = missing.len().saturating_sub(HEADER_CHUNK);
    let chunk = &missing[start..];
    let ListedHeaders { headers, closed } =
        fetch_listed_headers(ctx, session, folder, chunk, true, &[], None).await?;
    let fetched = headers.len() as u64;
    let (thread_ids, _) =
        store_headers(ctx, config, folder, headers, None, NewHeaders::Insert).await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }

    // Keep the oldest UID inside the bounded result. If the user later chooses
    // All, the unbounded worker can continue immediately below this point.
    let complete = start == 0;
    let bounded_min_uid = (if complete {
        uids.first()
    } else {
        chunk.first()
    })
    .copied()
    .map(i64::from)
    .or(folder.backfill_cursor)
    .unwrap_or(1);
    // Never move the deepest downloaded cursor forward when the user narrows
    // the window. If they later select All, already-cached history is not
    // needlessly fetched again.
    let min_uid = folder
        .backfill_cursor
        .map_or(bounded_min_uid, |existing| existing.min(bounded_min_uid));
    let fid = folder.id;
    let changed = ctx
        .db
        .write(move |conn| {
            // A step for an earlier mail history doesn't complete the one the
            // account has now. The app can stop before the worker sees the
            // new setting, so the store must not say that it does.
            let complete = complete
                && repo::accounts::get_config(conn, account_id)?
                    .is_some_and(|stored| stored.settings.mail_history == mail_history);
            repo::folders::set_backfill(conn, fid, Some(min_uid), complete)
        })
        .await?;
    if changed {
        ctx.bus
            .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
    }
    let already_present = total.saturating_sub(missing.len() as u64);
    ctx.bus.emit(CoreEvent::SyncProgress(SyncProgress {
        account_id,
        folder: folder.path.clone(),
        phase: "headers".into(),
        done: already_present.saturating_add(fetched).min(total),
        total,
    }));
    closed.map_or(Ok(()), Err)
}

async fn extend_history(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
) -> Result<()> {
    let Some(cursor) = folder.backfill_cursor else {
        return Ok(());
    };
    if cursor <= 1 {
        let fid = folder.id;
        let changed = ctx
            .db
            .write(move |conn| repo::folders::set_backfill(conn, fid, Some(1), true))
            .await?;
        if changed {
            ctx.bus.emit(CoreEvent::ServerOnlyUnreadChanged {
                account_id: config.id,
            });
        }
        return Ok(());
    }
    let hi = (cursor - 1).max(1) as u32;
    let lo = hi.saturating_sub(HISTORY_CHUNK - 1).max(1);
    // The UIDs first, so that the failure ledger can take exactly those a
    // FETCH the server cuts short leaves out: most numbers in a range may
    // belong to no message.
    let uids = imap::uid_search_between(session, lo, hi).await?;
    let ListedHeaders { headers, closed } =
        fetch_listed_headers(ctx, session, folder, &uids, true, &[], None).await?;
    let (thread_ids, _) =
        store_headers(ctx, config, folder, headers, None, NewHeaders::Insert).await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    let fid = folder.id;
    let new_cursor = lo as i64;
    let changed = ctx
        .db
        .write(move |conn| {
            repo::folders::set_backfill(conn, fid, Some(new_cursor), new_cursor <= 1)
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::ServerOnlyUnreadChanged {
            account_id: config.id,
        });
    }
    ctx.bus.emit(CoreEvent::SyncProgress(SyncProgress {
        account_id: config.id,
        folder: folder.path.clone(),
        phase: "history".into(),
        done: 0,
        total: 0,
    }));
    closed.map_or(Ok(()), Err)
}

/// Fetch on this connection, now, the bodies of `folder`'s new mail that
/// rules wait for (#238), as Thunderbird downloads new mail's bodies when its
/// filters need them. The background download walks the history and could
/// reach new mail only much later. Storing a body goes on with its rules.
/// `selected` is the folder that is open, if known.
async fn fetch_waiting_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    mut selected: Option<OpenFolder>,
) -> Result<()> {
    let folder_id = folder.id;
    let items = ctx
        .db
        .read(move |conn| repo::messages::rules_waiting_in(conn, folder_id))
        .await?;
    if items.is_empty() {
        return Ok(());
    }
    let chunk = BodyChunk {
        folder_id,
        folder_name: folder.path.clone(),
        uid_validity: folder.uidvalidity,
        items,
    };
    match fetch_body_chunk(ctx, config, session, &mut selected, &chunk).await {
        Ok(_) => Ok(()),
        Err(BodyChunkError::Reconnect(error)) => Err(error),
        // The rules settle without the body once they have waited long
        // enough.
        Err(BodyChunkError::Fatal(error)) => {
            tracing::warn!(account_id = config.id, %error, "receive: bodies for rules failed");
            Ok(())
        }
    }
}

/// Fetch on this connection the texts of the mail that came to `folder` after
/// the UID `after`, if it is little, so that no other connection signs in for
/// it. What is left out here comes with the background download, which the end
/// of the check wakes.
///
/// The connection also carries the user's changes and tells of new mail. So
/// this neither waits for the share of memory that the downloads of all
/// accounts have, nor goes on while a change waits for the server.
async fn fetch_new_texts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    after: u32,
) -> Result<()> {
    if ctx.metered.downloads_wait() {
        return Ok(());
    }
    let (account_id, folder_id) = (config.id, folder.id);
    let items = ctx
        .db
        .read(move |conn| {
            let most = NEW_TEXTS_MOST + 1;
            repo::messages::new_without_text(conn, account_id, folder_id, after, most)
        })
        .await?;
    if items.is_empty() || items.len() > NEW_TEXTS_MOST {
        return Ok(());
    }
    let started = std::time::Instant::now();
    // The background download asks again for those without a plan, and notes
    // what is wrong with them.
    let planned = match prepare_body_fetches(ctx, session, folder_id, &items).await {
        Ok((planned, _)) => planned,
        Err(error) => return leave_texts(ctx, config, session, folder, error).await,
    };
    for (sections, batch) in small_text_parts(planned) {
        let bytes = batch.iter().map(planned_text_bytes).sum();
        let Some(memory_permit) = try_reserve_background_body_bytes(bytes) else {
            break;
        };
        let change_waits = ctx
            .db
            .read(move |conn| queue::any_due(conn, account_id))
            .await?;
        if change_waits || started.elapsed() >= NEW_TEXTS_TIME {
            break;
        }
        let fetched = fetch_batch_texts(ctx, session, batch, &sections, memory_permit).await;
        let (decoded, memory_permit) = match fetched {
            Ok(fetched) => fetched,
            Err(BodyChunkError::Reconnect(error)) => {
                return leave_texts(ctx, config, session, folder, error).await;
            }
            Err(BodyChunkError::Fatal(error)) => return Err(error),
        };
        persist_selective_batch(
            ctx,
            account_id,
            SelectivePersistGuard::Background { folder_id },
            decoded,
            Some(memory_permit),
        )
        .await?;
    }
    Ok(())
}

/// Goes on without the texts of new mail after `error`. The check fails only
/// if the connection did, or if the server asks to wait. After an answer that
/// can't be read, the rest of the check has a new one, with `folder` open.
async fn leave_texts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    error: CoreError,
) -> Result<()> {
    match error {
        CoreError::ImapRefused(_) => {}
        CoreError::ImapParse(_) | CoreError::ResponseTooLarge { .. } => {
            imap::hang_up(session).await;
            *session = connect(ctx, config).await?;
            imap::select(session, &folder.path).await?;
        }
        error => return Err(error),
    }
    tracing::warn!(account_id = config.id, %error, "receive: texts of new mail left for later");
    Ok(())
}

/// The commands for the texts of a few new messages: those whose texts are in
/// the same sections, as many as one brings. The newest messages go first, up
/// to [`NEW_TEXTS_BYTES`] together. The ones over [`NEW_TEXT_ALONE`], without
/// text or fetched whole are left out.
fn small_text_parts(
    mut planned: Vec<PlannedBodyFetch>,
) -> Vec<(Vec<crate::mime::PartLocation>, Vec<PlannedBodyFetch>)> {
    planned.sort_unstable_by_key(|item| std::cmp::Reverse(item.uid));
    let mut parts = Vec::<(Vec<_>, Vec<PlannedBodyFetch>)>::new();
    let mut left = NEW_TEXTS_BYTES;
    for item in planned {
        let bytes = planned_text_bytes(&item);
        if item.plan.text_sections.is_empty()
            || fetch_receipt_whole(&item.plan)
            || bytes > NEW_TEXT_ALONE.min(left)
        {
            continue;
        }
        left -= bytes;
        let sections = item.plan.text_parts();
        let fits = parts.iter_mut().find(|(same, batch)| {
            let taken: u64 = batch.iter().map(planned_text_bytes).sum();
            *same == sections && taken + bytes <= NEW_TEXTS_PART
        });
        match fits {
            Some((_, batch)) => batch.push(item),
            None => parts.push((sections, vec![item])),
        }
    }
    parts
}

/// What `store_headers` does with headers that match no local message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewHeaders {
    Insert,
    /// Mail that came to the folder since sync last looked, in any folder.
    Arrived,
    /// Mail a server search found, kept like any other, with the folder's scan
    /// position where the live sync left it: it may be past mail the sync
    /// hasn't fetched yet.
    Found,
    /// Mail fetched only to link waiting local messages with the same
    /// Message-ID. Of the rest, only other copies of local messages are
    /// noted, and the folder's scan position stays where the live sync left
    /// it.
    Skip,
}

/// Store a header's MIME plan on a message already in the database, and
/// light its paperclip when the plan shows a file, as for a message sent from
/// here whose copy was stored without one. Returns the thread to refresh
/// when the paperclip changed.
fn store_known_plan(
    conn: &rusqlite::Connection,
    message_id: i64,
    thread_id: Option<i64>,
    plan: &crate::mime::MimePlan,
) -> Result<Option<i64>> {
    // The files of a draft edited here are those its save kept.
    let edited: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM messages
                           WHERE id = ?1 AND is_draft = 1 AND body_state = 'cached'
                             AND mime_plan_json IS NOT NULL)",
        )?
        .query_row([message_id], |row| row.get(0))?;
    if edited {
        return Ok(None);
    }
    repo::messages::set_mime_plan(conn, message_id, Some(plan))?;
    repo::messages::upsert_planned_attachments(conn, message_id, &plan.attachments)?;
    if !plan.has_file_attachments() {
        return Ok(None);
    }
    let updated = conn.execute(
        "UPDATE messages SET has_attachments = 1 WHERE id = ?1 AND has_attachments = 0",
        rusqlite::params![message_id],
    )?;
    let Some(thread_id) = thread_id.filter(|_| updated > 0) else {
        return Ok(None);
    };
    repo::threads::recompute(conn, thread_id)?;
    Ok(Some(thread_id))
}

/// Insert fetched headers. Returns `(all, fresh)` thread ids: `all` for list
/// refreshes, of the newly inserted messages, of those that moved to the
/// folder of their server copy and of those whose server copy showed a file
/// they were stored without, `fresh` only for threads that queued a
/// notification for an unread, incoming, recent message.
///
/// `notify_min_uid` is set for the Inbox's forward scan, whose new mail is
/// what rules sort (#238), as Thunderbird filters UIDs past the highest it
/// has seen. Mail from that UID on arrived while the account was followed,
/// and may notify.
async fn store_headers(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder: &Folder,
    headers: Vec<FetchedHeader>,
    notify_min_uid: Option<u32>,
    new_headers: NewHeaders,
) -> Result<(Vec<i64>, Vec<i64>)> {
    if headers.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let account_id = config.id;
    let folder_id = folder.id;
    let folder_role = folder.role.clone();

    let stored = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut importer = super::ingest::Importer::new(&tx, account_id)?;
            let sorter = notify_min_uid
                .map(|_| crate::rules::Sorter::load(&tx, account_id))
                .transpose()?;
            let mut max_uid: i64 = 0;
            let mut inserted = 0u32;
            let mut moved_threads = Vec::new();
            let mut stored = Vec::new();

            for fh in &headers {
                max_uid = max_uid.max(fh.uid as i64);

                // History FETCH ranges include messages awaiting expunge, and
                // flags can change between SEARCH and FETCH. Never import
                // these into the visible cache or generate arrival events.
                if fh.flags.deleted {
                    repo::sync_failures::clear_header(&tx, folder_id, fh.uid as i64)?;
                    continue;
                }

                // Already have this UID?
                if let Some(existing) =
                    repo::messages::by_folder_uid(&tx, folder_id, fh.uid as i64)?
                {
                    if let Some(plan) = fh.mime_plan.as_ref() {
                        moved_threads.extend(store_known_plan(
                            &tx,
                            existing.id,
                            existing.thread_id,
                            plan,
                        )?);
                    }
                    let _ = repo::sync_failures::clear_header(&tx, folder_id, fh.uid as i64);
                    continue;
                }

                // A sender or a subject that names no encoding is in that of
                // the text, which the plan may name.
                let named = fh
                    .mime_plan
                    .as_ref()
                    .and_then(|plan| plan.text_sections.first()?.charset.as_deref())
                    .and_then(crate::mime::TextEncoding::named);
                let parsed = match crate::mime::parse_header_block_with(
                    &fh.header_bytes,
                    named.as_ref(),
                ) {
                    Ok(p) => p,
                    Err(_) if new_headers == NewHeaders::Skip => continue,
                    Err(e) => {
                        let retry_at = now_ms() + 60_000;
                        repo::sync_failures::record_header(
                            &tx,
                            folder_id,
                            fh.uid as i64,
                            Some(retry_at),
                            &e.to_string(),
                            notify_min_uid.map(i64::from),
                        )?;
                        tracing::warn!(
                            account_id,
                            folder_id,
                            uid = fh.uid,
                            error = %e,
                            "could not parse fetched header; queued for retry",
                        );
                        continue;
                    }
                };

                // Dedupe: same Message-ID already stored (e.g. our own sent
                // message APPENDed earlier, or Gmail label duplication).
                let in_sent = folder_role.as_deref() == Some(roles::SENT);
                let is_draft = !in_sent
                    && (fh.flags.draft || folder_role.as_deref() == Some(roles::DRAFTS));
                let mut existing = match &parsed.message_id {
                    Some(mid) => repo::messages::of_server_message(
                        &tx,
                        account_id,
                        mid,
                        is_draft,
                        (!in_sent).then_some(folder_id),
                    )?,
                    None => None,
                };
                // A stable client marker survives providers rewriting Message-ID.
                // Never guess identity from a subject or a timestamp.
                if existing.is_none()
                    && in_sent
                    && let Some(submission_id) = parsed.submission_id.as_deref()
                {
                    existing = repo::messages::outgoing_sent_adoption_candidate(
                        &tx, account_id, folder_id, submission_id,
                    )?;
                }
                if let Some(existing) = existing {
                    // SMTP and IMAP workers run concurrently: the server copy
                    // can arrive before send_action commits local completion.
                    let sending = in_sent
                        && existing.raw_path.is_some()
                        && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM pending_actions a JOIN messages m ON m.id=a.message_id
                             WHERE a.message_id=?1 AND a.kind='send' AND a.state='inflight' AND m.is_draft=1)",
                            [existing.id], |r| r.get::<_, bool>(0),
                        )?;
                    // A copy in another folder can be the draft itself, moved
                    // there by another app.
                    if in_sent || (!is_draft && folder_role.as_deref() == Some(roles::INBOX)) {
                        repo::sent_drafts::note_arrived(&tx, existing.id)?;
                    }
                    let linked = (existing.uid.is_none() || sending)
                        && !repo::actions::has_active_move_from(&tx, existing.id, folder_id)?;
                    if linked {
                        repo::messages::set_uid_and_folder(
                            &tx,
                            existing.id,
                            folder_id,
                            Some(fh.uid as i64),
                        )?;
                        // Its copy on the server is in another folder.
                        if existing.folder_id != Some(folder_id) {
                            moved_threads.extend(existing.thread_id);
                        }
                    }
                    if let Some(plan) = fh.mime_plan.as_ref() {
                        moved_threads.extend(store_known_plan(
                            &tx,
                            existing.id,
                            existing.thread_id,
                            plan,
                        )?);
                    }
                    match existing.message_id.as_deref() {
                        // Should the message leave its folder, it is still here.
                        Some(message_id)
                            if !linked && folder_role.as_deref() != Some(roles::ALL) =>
                        {
                            repo::sync_failures::note_copy(
                                &tx,
                                folder_id,
                                fh.uid as i64,
                                message_id,
                            )?;
                        }
                        _ => {
                            repo::sync_failures::clear_header(&tx, folder_id, fh.uid as i64)?;
                        }
                    }
                    continue;
                }
                if new_headers == NewHeaders::Skip {
                    continue;
                }

                let imported = importer.insert(
                    &tx,
                    &parsed,
                    &super::ingest::Delivery {
                        folder_id,
                        folder_role: folder_role.as_deref(),
                        uid: Some(fh.uid as i64),
                        received_ms: fh.internal_date_ms,
                        seen: fh.flags.seen,
                        flagged: fh.flags.flagged,
                        draft: fh.flags.draft,
                        has_attachments: fh.has_attachments,
                        size: fh.size.map(|s| s as i64),
                        receipt_handled: fh.flags.mdn_sent,
                    },
                )?;
                let msg_id = imported.message_id;
                let repaired = repo::text_readings::was_repaired(
                    &tx,
                    account_id,
                    parsed.message_id.as_deref(),
                )?;
                let repairable = parsed.repair_differs
                    && crate::mime::repaired_header_block(&fh.header_bytes, None)
                        .is_ok_and(|other| !other.reads_as(&parsed));
                if repaired || repairable || parsed.reread && named.is_none() {
                    repo::text_readings::hold_header(&tx, msg_id, &fh.header_bytes)?;
                }
                if let Some(plan) = fh.mime_plan.as_ref() {
                    repo::messages::set_mime_plan(&tx, msg_id, Some(plan))?;
                    repo::messages::upsert_planned_attachments(&tx, msg_id, &plan.attachments)?;
                }
                let _ = repo::sync_failures::clear_header(&tx, folder_id, fh.uid as i64);
                inserted += 1;
                repo::labels::reconcile_keywords(&tx, msg_id, &fh.flags.keywords)?;
                repo::threads::recompute(&tx, imported.thread_id)?;
                stored.push(msg_id);
                // Mail from a blocked sender goes to Spam as it arrives.
                if crate::turn_away(&tx, msg_id)? {
                    continue;
                }
                // Then rules sort it. What they file away or mark read stays
                // silent.
                let sorted = match &sorter {
                    Some(sorter) => sorter.arrived(
                        &tx,
                        msg_id,
                        crate::rules::Arrival {
                            headers: Some(sorter.header_fields(&fh.header_bytes)),
                            text: None,
                            // The attachments are known with the body.
                            attachments_known: false,
                            keywords: fh.flags.keywords.clone(),
                        },
                    )?,
                    // A filter on the server can put it straight into another
                    // folder.
                    None if new_headers == NewHeaders::Arrived => crate::rules::Sorted {
                        ignored: crate::ignored_mail::arrived(&tx, msg_id, &fh.flags.keywords)?,
                        ..Default::default()
                    },
                    None => {
                        let keywords = &fh.flags.keywords;
                        crate::ignored_mail::note_keywords(&tx, msg_id, keywords, true)?;
                        crate::ignored_mail::found(&tx, msg_id)?;
                        Default::default()
                    }
                };
                if !sorted.unwanted {
                    importer.learn_contacts(&tx, &parsed, &imported)?;
                }
                // Only mail past the inbox watermark arrived while this
                // account was being followed.
                let live = notify_min_uid.is_some_and(|min_uid| fh.uid >= min_uid);
                if sorted.waiting {
                    importer.hold(&tx, &imported, live && !sorted.ignored)?;
                } else {
                    importer.announce(&tx, &imported, live && !sorted.silent())?;
                }
            }

            if max_uid > 0 && matches!(new_headers, NewHeaders::Insert | NewHeaders::Arrived) {
                repo::folders::set_last_seen_uid(&tx, folder_id, max_uid)?;
            }
            let (mut thread_ids, fresh_ids) = importer.finish(&tx)?;
            for thread_id in moved_threads {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            repo::search::index_messages(&tx, stored)?;
            tx.commit()?;
            if inserted > 0 {
                tracing::info!(
                    account_id,
                    folder = %folder_role.as_deref().unwrap_or("?"),
                    fetched = headers.len(),
                    inserted,
                    threads = thread_ids.len(),
                    "receive: stored new message headers",
                );
            }
            Ok((thread_ids, fresh_ids))
        })
        .await?;
    // A copy of what may have gone out proves that it did.
    if matches!(folder.role.as_deref(), Some(roles::SENT | roles::INBOX)) {
        queue::arrived::end_sends(ctx, account_id).await;
    }
    Ok(stored)
}

/// The flags that changed after the mod-sequence `since` in the mail the app
/// has seen of `folder`. All but the last batch are stored already. `None` if
/// the server turns that down, although it says it has CONDSTORE.
async fn fetch_changed_flags(
    ctx: &SyncCtx,
    session: &mut Session,
    folder: &Folder,
    since: i64,
) -> Result<Option<(KeptFlags, RemoteFlags)>> {
    let mut kept = KeptFlags::default();
    if folder.last_seen_uid == 0 {
        return Ok(Some((kept, Vec::new())));
    }
    let seen = format!("1:{}", folder.last_seen_uid);
    let mut changed = imap::ChangedFlags::ask(session, &seen, since).await?;
    loop {
        let batch = match changed.next(session, FLAG_BATCH).await {
            Err(CoreError::ImapRefused(reply)) => {
                tracing::info!(folder = %folder.path, %reply, "comparing the recent flags instead");
                return Ok(None);
            }
            batch => batch?,
        };
        if batch.len() < FLAG_BATCH {
            return Ok(Some((kept, batch)));
        }
        let stored = keep_flags(ctx, folder, batch).await?;
        kept.left |= stored.left;
        kept.search |= stored.search;
    }
}

/// Reconcile read/star flags for the most recent window of UIDs. Returns
/// whether that settled all of them.
async fn reconcile_flags(ctx: &SyncCtx, session: &mut Session, folder: &Folder) -> Result<bool> {
    let folder_id = folder.id;
    let max_uid = ctx
        .db
        .read(move |conn| repo::messages::max_uid_in_folder(conn, folder_id))
        .await?;
    let remote_flags = fetch_recent_flags(session, max_uid).await?;
    Ok(!keep_flags(ctx, folder, remote_flags).await?.left)
}

/// Stores the server's flags of `folder` in a job of its own.
async fn keep_flags(
    ctx: &SyncCtx,
    folder: &Folder,
    remote_flags: Vec<(u32, FetchedFlags)>,
) -> Result<KeptFlags> {
    if remote_flags.is_empty() {
        return Ok(KeptFlags::default());
    }
    let folder = folder.clone();
    let (changed, kept) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed_threads = Vec::new();
            let kept = store_flags(&tx, &folder, &remote_flags, &mut changed_threads)?;
            tx.commit()?;
            Ok((changed_threads, kept))
        })
        .await?;
    if !changed.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: changed,
        });
    }
    Ok(kept)
}

/// The flags of the most recent window of UIDs, up to `highest`.
async fn fetch_recent_flags(
    session: &mut Session,
    highest: i64,
) -> Result<Vec<(u32, FetchedFlags)>> {
    if highest == 0 {
        return Ok(Vec::new());
    }
    let lo = (highest - FLAG_WINDOW).max(1);
    imap::fetch_flags(session, &format!("{lo}:{highest}")).await
}

/// The flags the server has for messages, by UID.
type RemoteFlags = Vec<(u32, FetchedFlags)>;

/// What [`store_flags`] found besides.
#[derive(Clone, Copy, Debug, Default)]
struct KeptFlags {
    /// It left some for a change made here that is still on its way, which
    /// may be taken back.
    left: bool,
    /// A message is marked as deleted, or isn't here although the app has
    /// seen it, as after another program marked it and took that back. Only
    /// a comparison of the messages settles that.
    search: bool,
}

/// Stores the server's flags, and adds the threads they changed.
fn store_flags(
    conn: &Connection,
    folder: &Folder,
    remote_flags: &[(u32, FetchedFlags)],
    changed_threads: &mut Vec<i64>,
) -> Result<KeptFlags> {
    let mut kept = KeptFlags::default();
    let cursor = folder.backfill_cursor.unwrap_or(i64::MAX);
    for (uid, flags) in remote_flags {
        let uid = i64::from(*uid);
        let Some(row) = repo::messages::by_folder_uid(conn, folder.id, uid)? else {
            kept.search |= !flags.deleted && uid >= cursor;
            continue;
        };
        kept.search |= flags.deleted;
        // Local pending intent wins over remote state.
        if repo::actions::has_pending_for_message(conn, row.id)? {
            kept.left = true;
            continue;
        }
        let flags_changed = row.is_read != flags.seen || row.is_starred != flags.flagged;
        if flags_changed {
            repo::messages::set_flags(conn, row.id, flags.seen, flags.flagged)?;
        }
        let labels_changed = repo::labels::reconcile_keywords(conn, row.id, &flags.keywords)?;
        let ignored_changed =
            crate::ignored_mail::note_keywords(conn, row.id, &flags.keywords, true)?;
        // Another device sent or declined the read receipt.
        let receipt_answered =
            flags.mdn_sent && repo::messages::mark_receipt_handled(conn, row.id)?;
        if (flags_changed || labels_changed || ignored_changed || receipt_answered)
            && let Some(tid) = row.thread_id
        {
            repo::threads::recompute(conn, tid)?;
            if !changed_threads.contains(&tid) {
                changed_threads.push(tid);
            }
        }
    }
    Ok(kept)
}

/// Remove local messages that vanished or are marked `\\Deleted` on the
/// server (within the synced window). Search the whole folder so this also
/// repairs cached messages outside the recent flag-reconciliation window.
/// Re-import missing visible UIDs in that window as well: another client can
/// clear `\\Deleted` without assigning a new UID or advancing UIDNEXT.
/// Returns whether that settled all of them.
async fn reconcile_mailbox(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
) -> Result<bool> {
    let mut may_wait = true;
    let (changed, missing, left) = loop {
        // Each time anew: mail that came while much was removed isn't among
        // what the server had before.
        let remote_uids = imap::uid_search_undeleted(session).await?;
        let compared = folder.clone();
        let job = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed = Vec::new();
            let found = remove_gone(&tx, &compared, &remote_uids, may_wait, &mut changed)?;
            tx.commit()?;
            Ok((changed, found))
        });
        match job.await? {
            (changed, Compared::Missing(missing, left)) => break (changed, missing, left),
            (_, Compared::MuchGone(gone)) => remove_in_portions(ctx, folder, gone).await?,
        }
        // What is left by now has work of its own queued, or is new.
        may_wait = false;
    };

    if !changed.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: changed,
        });
    }
    fetch_missing(ctx, config, session, folder, &missing).await?;
    Ok(!left)
}

/// What [`remove_gone`] found.
enum Compared {
    /// The server's messages that are missing here, a batch of them at most,
    /// and whether some were left: more that are missing, or one that a change
    /// made here is still on its way for. What was gone is removed.
    Missing(Vec<u32>, bool),
    /// More than [`GONE_CHUNK`] messages are gone, by their ids and UIDs, and
    /// nothing was changed.
    MuchGone(Vec<(i64, i64)>),
}

/// Removes the messages `gone` from `folder` in jobs of [`GONE_CHUNK`], each
/// with its conversations, so that the store is right after each. The folder
/// has to be compared again after it, which also makes good a stop midway:
/// nothing notes here that the folder is up to date.
async fn remove_in_portions(ctx: &SyncCtx, folder: &Folder, gone: Vec<(i64, i64)>) -> Result<()> {
    // As a download, this has the log copied beside it, and the search index
    // isn't joined again and again for what is deleted from it.
    let _bulk = (!gone.is_empty()).then(|| ctx.db.bulk_writes());
    for portion in gone.chunks(GONE_CHUNK) {
        ctx.db.bulk_turn().await;
        let (portion, folder) = (portion.to_vec(), folder.clone());
        let changed = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                // The UIDs of a folder made anew say nothing about these.
                let same = repo::folders::get(&tx, folder.id)?
                    .is_some_and(|now| now.uidvalidity == folder.uidvalidity);
                if !same {
                    return Ok(None);
                }
                let mut threads = Vec::new();
                remove_each(&tx, &folder, &portion, &mut threads)?;
                tx.commit()?;
                Ok(Some(threads))
            })
            .await?;
        let Some(thread_ids) = changed else {
            break;
        };
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }
    Ok(())
}

/// Removes the messages of `folder` that aren't among the server's, and adds
/// the threads they were in. If that is much and `may_wait`, it is left to
/// [`remove_in_portions`].
fn remove_gone(
    conn: &Connection,
    folder: &Folder,
    remote_uids: &[u32],
    may_wait: bool,
    changed_threads: &mut Vec<i64>,
) -> Result<Compared> {
    let folder_id = folder.id;
    let cursor = folder.backfill_cursor.unwrap_or(i64::MAX);
    let remote: HashSet<i64> = remote_uids.iter().map(|uid| i64::from(*uid)).collect();
    let local = repo::messages::uids_in_folder(conn, folder_id)?;
    let gone: Vec<(i64, i64)> = local
        .iter()
        .copied()
        .filter(|(_, uid)| *uid >= cursor && !remote.contains(uid))
        .collect();
    if may_wait && gone.len() > GONE_CHUNK {
        return Ok(Compared::MuchGone(gone));
    }
    let local_uids: HashSet<i64> = local.iter().map(|(_, uid)| *uid).collect();
    let retried = repo::sync_failures::header_uids(conn, folder_id)?;
    // Bound recovery to already-scanned history and one batch per pass. The
    // live and history workers own everything outside it, and the failure
    // ledger the UIDs it tries again by itself.
    let missing: Vec<u32> = remote_uids
        .iter()
        .copied()
        .filter(|uid| {
            let uid = i64::from(*uid);
            uid >= cursor
                && uid <= folder.last_seen_uid
                && !local_uids.contains(&uid)
                && !retried.contains(&uid)
        })
        .take(HEADER_CHUNK)
        .collect();
    let mut left = missing.len() == HEADER_CHUNK;
    repo::sync_failures::forget_copies(conn, folder_id, |uid| remote.contains(&uid))?;
    left |= remove_each(conn, folder, &gone, changed_threads)?;
    Ok(Compared::Missing(missing, left))
}

/// Removes the messages `gone` from `folder`, each as its id and UID, and adds
/// the threads they were in. Returns whether one stayed that a change made here
/// is still on its way for.
fn remove_each(
    conn: &Connection,
    folder: &Folder,
    gone: &[(i64, i64)],
    changed_threads: &mut Vec<i64>,
) -> Result<bool> {
    let mut left: Vec<String> = Vec::new();
    let mut waits = false;
    for &(id, uid) in gone {
        // It may have moved or got another UID since it was listed.
        let Some(row) = repo::messages::get_row(conn, id)?
            .filter(|row| row.folder_id == Some(folder.id) && row.uid == Some(uid))
        else {
            continue;
        };
        // Skip if a pending action is mid-flight for it (a local move
        // produces exactly this state).
        if repo::actions::has_pending_for_message(conn, id)? {
            waits = true;
            continue;
        }
        if !repo::messages::detach_edited_draft(conn, id)? {
            repo::messages::delete(conn, id)?;
        }
        left.extend(row.message_id);
        if let Some(tid) = row.thread_id {
            repo::threads::recompute(conn, tid)?;
            if !changed_threads.contains(&tid) {
                changed_threads.push(tid);
            }
        }
    }
    // Mail that is elsewhere on the server too, or here under a new UID, is
    // fetched from there at the end of the cycle.
    repo::sync_failures::want_copies(conn, folder.account_id, &left)?;
    Ok(waits)
}

/// Fetches mail of `folder` that a comparison missed here. It is a list
/// update, never a new-mail notification.
async fn fetch_missing(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    folder: &Folder,
    missing: &[u32],
) -> Result<()> {
    let ListedHeaders { headers, closed } =
        fetch_listed_headers(ctx, session, folder, missing, true, &[], None).await?;
    let (thread_ids, _) =
        store_headers(ctx, config, folder, headers, None, NewHeaders::Insert).await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    closed.map_or(Ok(()), Err)
}

/// One folder's matches for a page of a server search, below where the last
/// page stopped in it.
struct FolderMatches {
    /// Those not kept here, newest UID first and a page of them at most, each
    /// with when the server got it.
    queue: std::collections::VecDeque<(u32, i64)>,
    /// The server matched more of those than the queue holds.
    truncated: bool,
    /// Those kept here, as (UID, message id), newest first.
    kept: Vec<(u32, i64)>,
}

/// Searches the account's folders on its IMAP server for `tree`, below where
/// `cursor` left each folder: the newest `limit` matches not kept here, which
/// are fetched as their headers and kept, and the matches kept here already
/// that the page passes. Their bodies come when opened.
async fn search_server(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    tree: &crate::search::Expr,
    cursor: &ServerSearchCursor,
    limit: usize,
) -> Result<ServerHits> {
    use crate::search::server::{self, Folders, ImapSearch};
    let criteria = match server::imap(tree, &chrono::Local) {
        ImapSearch::Nothing => {
            return Ok(ServerHits {
                message_ids: Vec::new(),
                next: None,
            });
        }
        // Spelled as RFC 3501 writes it: some servers refuse `utf-8`.
        ImapSearch::Criteria { criteria, utf8 } if utf8 => format!("CHARSET UTF-8 {criteria}"),
        ImapSearch::Criteria { criteria, .. } => criteria,
    };
    // Literals hold the only line breaks in the criteria. They go without
    // waiting where the server takes them so.
    let literals = if criteria.contains('\n') {
        imap::capabilities(session).await?.literals
    } else {
        imap::Literals::default()
    };
    let scope = server::search_folders(tree);
    let account_id = config.id;
    let (folders, archived) = ctx
        .db
        .read(move |conn| {
            let folders = repo::folders::list(conn, Some(account_id))?;
            Ok((folders, repo::folders::archived(conn, account_id)?))
        })
        .await?;
    let folders = folders
        .into_iter()
        .filter(|folder| folder.selectable)
        .filter(|folder| match &scope {
            Folders::Roles(roles) => {
                let role = folder.role.as_deref();
                let role = role.or(archived.contains(&folder.id).then_some(roles::ARCHIVE));
                role.is_some_and(|role| roles.contains(&role))
            }
            Folders::All => true,
            Folders::Usual => !matches!(folder.role.as_deref(), Some("trash" | "spam")),
        })
        .collect::<Vec<_>>();

    // One UID SEARCH covers one folder.
    let mut matches = Vec::with_capacity(folders.len());
    for folder in &folders {
        let below = cursor
            .below
            .iter()
            .find(|(id, _)| *id == folder.id)
            .map(|(_, uid)| *uid);
        match imap::select(session, &folder.path).await {
            Ok(_) => {}
            // A folder the server won't open has nothing to find.
            Err(CoreError::ImapRefused(reply)) => {
                tracing::debug!(account_id, folder = %folder.path, %reply, "search skips a folder");
                matches.push(FolderMatches {
                    queue: Default::default(),
                    truncated: false,
                    kept: Vec::new(),
                });
                continue;
            }
            Err(error) => return Err(error),
        }
        let mut uids = imap::uid_search_matching(session, &criteria, literals).await?;
        uids.retain(|uid| below.is_none_or(|below| *uid < below));
        let folder_id = folder.id;
        let wanted = uids.clone();
        let kept_ids = ctx
            .db
            .read(move |conn| repo::messages::by_uids(conn, folder_id, &wanted))
            .await?;
        let kept = uids
            .iter()
            .filter_map(|uid| Some((*uid, *kept_ids.get(uid)?)))
            .collect::<Vec<_>>();
        let mut missing = uids
            .into_iter()
            .filter(|uid| !kept_ids.contains_key(uid))
            .collect::<Vec<_>>();
        let truncated = missing.len() > limit;
        missing.truncate(limit);
        let dates = if missing.is_empty() {
            HashMap::new()
        } else {
            imap::fetch_internal_dates(session, &imap::normalized_uid_set(&missing)?)
                .await?
                .into_iter()
                .collect::<HashMap<_, _>>()
        };
        // One expunged since the SEARCH has nothing to show.
        let queue = missing
            .into_iter()
            .filter_map(|uid| Some((uid, dates.get(&uid)?.unwrap_or_default())))
            .collect();
        matches.push(FolderMatches {
            queue,
            truncated,
            kept,
        });
    }

    // The newest new mail of every folder's, one page of it. Each folder
    // gives its own in UID order, so a page stops in a folder at one UID and
    // the next page goes on below it without missing any.
    let mut taken: Vec<Vec<u32>> = folders.iter().map(|_| Vec::new()).collect();
    for _ in 0..limit {
        let Some(newest) = matches
            .iter()
            .enumerate()
            .filter_map(|(index, found)| {
                found.queue.front().map(|(uid, date)| (index, *date, *uid))
            })
            .max_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)))
            .map(|(index, ..)| index)
        else {
            break;
        };
        if let Some((uid, _)) = matches[newest].queue.pop_front() {
            taken[newest].push(uid);
        }
    }

    // What the page passed in each folder: all of it once nothing new is
    // left there, else down to the last new message it took. The matches
    // kept here among that come with the page.
    let mut message_ids = Vec::new();
    let mut below = cursor.below.clone();
    let mut more = false;
    for ((folder, found), uids) in folders.iter().zip(&matches).zip(&taken) {
        let exhausted = found.queue.is_empty() && !found.truncated;
        more |= !exhausted;
        let lowest = if exhausted {
            found
                .kept
                .iter()
                .map(|(uid, _)| *uid)
                .chain(uids.iter().copied())
                .min()
        } else {
            uids.last().copied()
        };
        let Some(lowest) = lowest else { continue };
        message_ids.extend(
            found
                .kept
                .iter()
                .filter(|(uid, _)| *uid >= lowest)
                .map(|(_, message_id)| *message_id),
        );
        match below.iter_mut().find(|(id, _)| *id == folder.id) {
            Some((_, uid)) => *uid = (*uid).min(lowest),
            None => below.push((folder.id, lowest)),
        }
    }

    // The new mail comes as its headers.
    for (folder, uids) in folders.iter().zip(taken) {
        if uids.is_empty() {
            continue;
        }
        match imap::select(session, &folder.path).await {
            Ok(_) => {}
            Err(CoreError::ImapRefused(_)) => continue,
            Err(error) => return Err(error),
        }
        let headers = imap::fetch_headers(session, &imap::normalized_uid_set(&uids)?).await?;
        let (thread_ids, _) =
            store_headers(ctx, config, folder, headers, None, NewHeaders::Found).await?;
        let folder_id = folder.id;
        let stored = ctx
            .db
            .read(move |conn| repo::messages::by_uids(conn, folder_id, &uids))
            .await?;
        message_ids.extend(stored.into_values());
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }
    Ok(ServerHits {
        message_ids,
        next: more.then(|| ServerSearchCursor {
            below,
            ..ServerSearchCursor::default()
        }),
    })
}

/// One unit of backfill-pool work: a single folder's chunk of UIDs, pulled in
/// one batched FETCH.
struct BodyChunk {
    folder_id: i64,
    folder_name: String,
    uid_validity: Option<i64>,
    /// (message_id, uid) pairs.
    items: Vec<(i64, i64)>,
}

struct CurrentBodyRow {
    folder_id: Option<i64>,
    uid: Option<i64>,
    body_state: String,
}

fn current_body_row(
    conn: &rusqlite::Connection,
    message_id: i64,
) -> Result<Option<CurrentBodyRow>> {
    Ok(conn
        .prepare_cached("SELECT folder_id, uid, body_state FROM messages WHERE id = ?1")?
        .query_row(rusqlite::params![message_id], |row| {
            Ok(CurrentBodyRow {
                folder_id: row.get(0)?,
                uid: row.get(1)?,
                body_state: row.get(2)?,
            })
        })
        .optional()?)
}

fn is_current_background_row(row: &CurrentBodyRow, folder_id: i64, uid: i64) -> bool {
    row.folder_id == Some(folder_id) && row.uid == Some(uid) && row.body_state == "none"
}

enum BodyChunkError {
    /// The selected IMAP protocol stream is no longer safe to reuse. Reconnect
    /// and reduce the request before retrying.
    Reconnect(CoreError),
    /// A local DB/task/persistence error cannot be repaired by reconnecting to
    /// IMAP or bisecting the same request.
    Fatal(CoreError),
}

fn classify_body_chunk_error(error: CoreError) -> BodyChunkError {
    match error {
        error @ (CoreError::Imap(_)
        | CoreError::ImapRefused(_)
        | CoreError::ImapParse(_)
        | CoreError::Network(_)
        | CoreError::ResponseTooLarge { .. }
        | CoreError::Offline
        | CoreError::RateLimited { .. }) => BodyChunkError::Reconnect(error),
        error => BodyChunkError::Fatal(error),
    }
}

#[derive(Clone)]
struct PlannedBodyFetch {
    message_id: i64,
    uid: u32,
    plan: crate::mime::MimePlan,
    /// The sender's country ([`crate::mime::country_of`]).
    country: Option<String>,
}

struct DecodedSelectiveContent {
    message_id: i64,
    uid: u32,
    plan: crate::mime::MimePlan,
    text: SelectiveText,
    /// The text as a repair of its encoding reads it, when that's another way.
    repaired: Option<SelectiveText>,
    calendar_parts: Vec<String>,
}

/// The text of a message, from its sections.
struct SelectiveText {
    text_body: Option<String>,
    html_body: Option<String>,
    /// See [`crate::mime::ParsedBody::written`].
    written: Option<crate::mime::WrittenBody>,
    snippet: String,
    /// The encoding the message's own text is in, when that shows.
    encoding: Option<crate::mime::TextEncoding>,
    /// The one its letters show, for a repair.
    encoding_shown: Option<crate::mime::TextEncoding>,
}

impl SelectiveText {
    /// `sections` hold each text with the message of the plan it is in, if
    /// it's in one the message carries. `repaired` takes them as a repair of
    /// their encoding reads them.
    fn of(
        plan: &crate::mime::MimePlan,
        sections: &[(Option<u16>, crate::mime::DecodedTextSection)],
        repaired: bool,
    ) -> Self {
        let mut plain = Vec::new();
        let mut html = Vec::new();
        let (mut encoding, mut encoding_shown) = (None, None);
        // The text of each message the body shows (#455), as `plain` and
        // `html` are the message's own.
        let mut shown = vec![(Vec::new(), Vec::new()); plan.messages.len()];
        for (message, section) in sections {
            let section = match &section.repaired {
                Some(other) if repaired => other.as_ref(),
                _ => section,
            };
            let (texts, htmls) = match message.and_then(|index| shown.get_mut(usize::from(index))) {
                Some((texts, htmls)) => (texts, htmls),
                None => {
                    let found = section.encoding.as_ref();
                    encoding = encoding.or_else(|| found.cloned());
                    encoding_shown =
                        encoding_shown.or_else(|| found.filter(|found| found.is_shown()).cloned());
                    (&mut plain, &mut html)
                }
            };
            match section.kind {
                crate::mime::TextSectionKind::Plain => texts.push(section.content.clone()),
                crate::mime::TextSectionKind::Html => htmls.push(section.content.clone()),
                crate::mime::TextSectionKind::Calendar => {}
            }
        }
        let html_body = (!html.is_empty()).then(|| html.join("\n"));
        // Mail without a plain part reads as its HTML, as a whole message does.
        let text_body = (!plain.is_empty())
            .then(|| plain.join("\n\n"))
            .or_else(|| html_body.as_deref().map(crate::mime::html_to_text));
        let messages = crate::mime::planned_messages(&plan.messages, shown);
        let written = (!messages.is_empty()).then(|| crate::mime::WrittenBody {
            text: text_body.clone(),
            html: html_body.clone(),
        });
        let (text_body, html_body) = crate::mime::with_messages(text_body, html_body, &messages);
        let snippet = crate::mime::make_body_snippet(text_body.as_deref(), html_body.as_deref());
        Self {
            text_body,
            html_body,
            written,
            snippet,
            encoding,
            encoding_shown,
        }
    }
}

#[derive(Clone, Copy)]
enum SelectivePersistGuard {
    Background { folder_id: i64 },
    Priority { folder_id: i64 },
}

impl SelectivePersistGuard {
    fn folder_id(self) -> i64 {
        match self {
            Self::Background { folder_id } | Self::Priority { folder_id } => folder_id,
        }
    }
}

/// A read receipt that came back (RFC 8098) is fetched whole when it's this
/// small, as they nearly always are: its report part and the fields that
/// stand in for what some reporters leave out then arrive together. A
/// larger one returns the original message with its files, and is cached
/// like any other message.
pub(crate) const WHOLE_RECEIPT_LIMIT: u64 = 256 * 1024;

fn fetch_receipt_whole(plan: &crate::mime::MimePlan) -> bool {
    plan.carries_disposition_report() && plan.encoded_size() <= WHOLE_RECEIPT_LIMIT
}

/// A message larger than this app keeps, which it neither fetches whole nor
/// caches.
fn too_large_error() -> CoreError {
    CoreError::Imap(format!(
        "message exceeds the {} MiB local safety limit",
        crate::MAX_CACHED_MESSAGE_BYTES / (1024 * 1024)
    ))
}

fn can_persist_selective_content(
    row: &CurrentBodyRow,
    guard: SelectivePersistGuard,
    uid: u32,
) -> bool {
    let (folder_id, expected_state) = match guard {
        SelectivePersistGuard::Background { folder_id } => (folder_id, "none"),
        SelectivePersistGuard::Priority { folder_id } => (folder_id, "fetching"),
    };
    row.folder_id == Some(folder_id)
        && row.uid == Some(i64::from(uid))
        && row.body_state == expected_state
}

// All accounts share admission for background body batches. This budgets
// encoded BODYSTRUCTURE estimates, not decoded strings or total process RSS.
// Oversized single messages run alone; foreground message reads stay independent.
const BACKGROUND_BODY_BUDGET_KIB: u32 = 16 * 1024;
static BACKGROUND_BODY_BUDGET: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();

fn background_body_budget() -> std::sync::Arc<tokio::sync::Semaphore> {
    BACKGROUND_BODY_BUDGET
        .get_or_init(|| {
            std::sync::Arc::new(tokio::sync::Semaphore::new(
                BACKGROUND_BODY_BUDGET_KIB as usize,
            ))
        })
        .clone()
}

fn background_body_permits(bytes: u64) -> u32 {
    bytes
        .div_ceil(1024)
        .clamp(1, u64::from(BACKGROUND_BODY_BUDGET_KIB)) as u32
}

pub(crate) async fn reserve_background_body_bytes(bytes: u64) -> tokio::sync::OwnedSemaphorePermit {
    background_body_budget()
        .acquire_many_owned(background_body_permits(bytes))
        .await
        .expect("body budget is never closed")
}

/// [`reserve_background_body_bytes`], if they are free now.
fn try_reserve_background_body_bytes(bytes: u64) -> Option<tokio::sync::OwnedSemaphorePermit> {
    background_body_budget()
        .try_acquire_many_owned(background_body_permits(bytes))
        .ok()
}

fn planned_text_bytes(item: &PlannedBodyFetch) -> u64 {
    item.plan
        .text_sections
        .iter()
        .map(|section| u64::from(section.size))
        .sum::<u64>()
        .max(1)
}

/// Split one shared-layout group by both UID count and BODYSTRUCTURE's encoded
/// byte estimate. The first oversized message still gets its own batch.
fn selective_fetch_batches(
    items: Vec<PlannedBodyFetch>,
    max_bytes: u64,
) -> Vec<Vec<PlannedBodyFetch>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut bytes = 0u64;
    for item in items {
        let item_bytes = planned_text_bytes(&item);
        if !batch.is_empty()
            && (batch.len() >= BODY_FETCH_CHUNK || bytes.saturating_add(item_bytes) > max_bytes)
        {
            batches.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes = bytes.saturating_add(item_bytes);
        batch.push(item);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[cfg(test)]
mod content_batch_tests {
    use super::*;
    use crate::db::testutil;

    /// The plan of the BODYSTRUCTURE a FETCH response gives.
    fn planned(response: &[u8]) -> crate::mime::MimePlan {
        use async_imap::imap_proto::{AttributeValue, Response};
        let (_, Response::Fetch(_, attributes)) = Response::parse(response).unwrap() else {
            panic!("not a FETCH response");
        };
        attributes
            .iter()
            .find_map(|attribute| match attribute {
                AttributeValue::BodyStructure(structure) => {
                    Some(crate::mime::plan_bodystructure(structure))
                }
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn issue_455_selective_content_shows_a_forwarded_message_below_the_body() {
        let plan = planned(b"* 1 FETCH (UID 7 BODYSTRUCTURE ((\"text\" \"plain\" NIL NIL NIL \"7bit\" 12 1 NIL NIL NIL NIL)\
            (\"message\" \"rfc822\" NIL NIL NIL \"7bit\" 300 (\"Tue, 17 Nov 2026 12:00:00 +0900\" \"Original message\" \
            ((NIL NIL \"original\" \"example.com\")) NIL NIL NIL NIL NIL NIL NIL) \
            ((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"quoted-printable\" 18 1 NIL NIL NIL NIL)\
            (\"text\" \"html\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 30 1 NIL NIL NIL NIL) \"alternative\" (\"boundary\" \"alt\") NIL NIL NIL) \
            6 NIL (\"inline\" NIL) NIL NIL) \"mixed\" (\"boundary\" \"b\") NIL NIL NIL))\r\n");
        let section = |section: &str, header: &str, body: &str| imap::FetchedSection {
            section: section.into(),
            mime_header: format!("{header}\r\n\r\n").into_bytes(),
            body: body.as_bytes().to_vec(),
        };
        let content = decode_selective_content(
            PlannedBodyFetch {
                message_id: 1,
                uid: 7,
                plan,
                country: None,
            },
            vec![
                section("1", "Content-Type: text/plain", "Outer body."),
                section(
                    "2.1",
                    "Content-Type: text/plain; charset=utf-8\r\n\
                     Content-Transfer-Encoding: quoted-printable",
                    "Forwarded=20body.",
                ),
                section(
                    "2.2",
                    "Content-Type: text/html; charset=utf-8",
                    "<p>Forwarded <b>body</b>.</p>",
                ),
            ],
        )
        .unwrap();
        assert_eq!(
            content.text.text_body.as_deref(),
            Some(
                "Outer body.\n\n---------- Forwarded message ----------\n\
                 From: original@example.com\n\
                 Date: Tue, 17 Nov 2026 12:00:00 +0900\n\
                 Subject: Original message\n\n\
                 Forwarded body."
            )
        );
        let html = content.text.html_body.unwrap();
        let outer = html.find("Outer body.").unwrap();
        let block = html.find("flectar-embedded-message").unwrap();
        let body = html.find("<p>Forwarded <b>body</b>.</p>").unwrap();
        assert!(outer < block && block < body, "{html}");
        assert!(content.text.snippet.starts_with("Outer body."));
        // What a reply quotes, and what a forward and a draft take (#257).
        let written = content.text.written.unwrap();
        assert_eq!(written.text.as_deref(), Some("Outer body."));
        assert_eq!(written.html, None);
    }

    #[test]
    fn selective_content_without_a_plain_part_reads_its_text_from_its_html() {
        let plan = planned(
            b"* 1 FETCH (UID 7 BODYSTRUCTURE (\"text\" \"html\" (\"charset\" \"utf-8\") \
              NIL NIL \"7bit\" 44 1 NIL NIL NIL NIL))\r\n",
        );
        let section = plan.text_sections[0].section.clone();
        let content = decode_selective_content(
            PlannedBodyFetch {
                message_id: 1,
                uid: 7,
                plan,
                country: None,
            },
            vec![imap::FetchedSection {
                section,
                mime_header: b"Content-Type: text/html; charset=utf-8\r\n\r\n".to_vec(),
                body: b"<div>Your order</div><div>has shipped</div>".to_vec(),
            }],
        )
        .unwrap();
        // Search reads all of it, not just the preview.
        assert_eq!(
            content.text.text_body.as_deref(),
            Some("Your order\nhas shipped\n")
        );
        assert_eq!(content.text.snippet, "Your order has shipped");
    }

    #[test]
    fn a_ticket_attached_as_a_file_is_read_and_a_broken_one_skipped() {
        use base64::Engine;
        let ticket = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:ticket-1@example.com\r\n\
                      DTSTART:20270115T190000Z\r\nSUMMARY:Concert\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let plan = planned(
            b"* 1 FETCH (UID 7 BODYSTRUCTURE (\
              (\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 11 1 NIL NIL NIL NIL)\
              (\"application\" \"octet-stream\" (\"name\" \"Ticket.ics\") NIL NIL \"base64\" 300 \
               NIL (\"attachment\" (\"filename\" \"Ticket.ics\")) NIL NIL)\
              (\"application\" \"ics\" (\"name\" \"seat.ics\") NIL NIL \"base64\" 16 \
               NIL (\"attachment\" (\"filename\" \"seat.ics\")) NIL NIL) \
              \"mixed\" (\"boundary\" \"b\") NIL NIL NIL))\r\n",
        );
        assert_eq!(plan.text_parts().len(), 3);
        let section = |section: &str, mime_header: &str, body: &[u8]| imap::FetchedSection {
            section: section.into(),
            mime_header: mime_header.as_bytes().to_vec(),
            body: body.to_vec(),
        };
        let file =
            "Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        let content = decode_selective_content(
            PlannedBodyFetch {
                message_id: 1,
                uid: 7,
                plan,
                country: None,
            },
            vec![
                section(
                    "1",
                    "Content-Type: text/plain; charset=utf-8\r\n\r\n",
                    b"Your order.",
                ),
                section(
                    "2",
                    file,
                    base64::engine::general_purpose::STANDARD
                        .encode(ticket)
                        .as_bytes(),
                ),
                section("3", file, b"!! not Base64 !!"),
            ],
        )
        .unwrap();
        assert_eq!(content.text.text_body.as_deref(), Some("Your order."));
        assert_eq!(content.calendar_parts, [ticket]);
        // Its body shows no message, and is as it was written.
        assert_eq!(content.text.written, None);
    }

    #[test]
    fn content_retries_escalate_at_exact_boundaries_and_reset_when_cleared() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, id) = testutil::seed_message(&conn, "sender@test.dev", "Retry", false);
        let mut now = 1_000;
        let delays = [60_000; 5]
            .into_iter()
            .chain([900_000; 15])
            .chain([86_400_000; 2]);
        for (index, delay) in delays.enumerate() {
            record_content_failure_details_at(&mut conn, vec![(id, "decode".into())], now).unwrap();
            let deadline = now + delay;
            assert!(
                repo::sync_failures::due_content(&conn, 1, deadline - 1, 10)
                    .unwrap()
                    .is_empty()
            );
            let due = repo::sync_failures::due_content(&conn, 1, deadline, 10).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].message_id, Some(id));
            assert_eq!(due[0].attempts, index as i64 + 1);
            assert_eq!(due[0].next_retry_at, Some(deadline));
            assert_eq!(due[0].created_at, 1_000);
            assert_eq!(due[0].updated_at, now);
            now = deadline;
        }

        // Retry counts are per message, and clearing a recovered message
        // restarts the short delay without affecting other messages.
        let (_, fresh) = testutil::seed_message(&conn, "sender@test.dev", "Fresh", false);
        record_content_failure_details_at(&mut conn, vec![(fresh, "fetch".into())], now).unwrap();
        assert_eq!(
            repo::sync_failures::content_attempts(&conn, id).unwrap(),
            22
        );
        repo::sync_failures::clear_content(&conn, id).unwrap();
        record_content_failure_details_at(&mut conn, vec![(id, "fetch".into())], now).unwrap();
        let due = repo::sync_failures::due_content(&conn, 1, now + 60_000, 10).unwrap();
        assert_eq!(due.len(), 2);
        for failure in due {
            assert_eq!(failure.attempts, 1);
            assert_eq!(failure.next_retry_at, Some(now + 60_000));
            assert_eq!(failure.last_error, "fetch");
        }
    }

    #[test]
    fn content_failure_batch_rolls_back_when_attempt_count_cannot_be_read() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, first) = testutil::seed_message(&conn, "sender@test.dev", "First", false);
        let (_, second) = testutil::seed_message(&conn, "sender@test.dev", "Second", false);
        let failure =
            repo::sync_failures::record_content_at(&conn, second, Some(123), "old", 1).unwrap();
        // SQLite permits a non-integer value in this column. Reading it must
        // fail rather than silently scheduling a new one-minute retry.
        conn.execute(
            "UPDATE sync_failures SET attempts = 'invalid' WHERE id = ?1",
            [failure],
        )
        .unwrap();
        assert!(
            record_content_failure_details_at(
                &mut conn,
                vec![(first, "new".into()), (second, "new".into())],
                1_000,
            )
            .is_err()
        );
        assert_eq!(
            repo::sync_failures::content_attempts(&conn, first).unwrap(),
            0
        );
        let stored: (String, i64, String) = conn
            .query_row(
                "SELECT attempts, next_retry_at, last_error FROM sync_failures WHERE id = ?1",
                [failure],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(stored, ("invalid".into(), 123, "old".into()));
    }

    #[test]
    fn late_content_failures_skip_cached_and_deleted_messages() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, cached) = testutil::seed_message(&conn, "sender@test.dev", "Cached", false);
        let (_, deleted) = testutil::seed_message(&conn, "sender@test.dev", "Deleted", false);
        repo::messages::set_body_state(&conn, cached, "cached").unwrap();
        repo::messages::delete(&conn, deleted).unwrap();
        record_content_failure_details_at(
            &mut conn,
            vec![(cached, "late".into()), (deleted, "late".into())],
            1_000,
        )
        .unwrap();
        assert!(
            repo::sync_failures::due_content(&conn, 1, i64::MAX, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn mail_waits_for_its_text_only_under_a_protocol_that_fetches_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        db.write(|conn| {
            testutil::seed_account(conn);
            testutil::seed_message(conn, "sender@test.dev", "Waiting", false);
            // Inside the account's mail history, where the count ends.
            conn.execute("UPDATE messages SET date = ?1", [now_ms()])?;
            conn.execute("UPDATE folders SET backfill_done = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let waiting = |status: SyncStatus| {
            status
                .background
                .map(|progress| (progress.phase, progress.done, progress.total))
        };
        assert_eq!(
            waiting(status_for_account(&db, 1).await.unwrap()),
            Some(("content".to_string(), 0, 1))
        );

        // The account moves to JMAP: its mail loses the UIDs and waits to be
        // matched with the server's copies, not for its text. The count the
        // status leaves out for such an account finds nothing.
        let left_out = db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
                    [],
                )?;
                conn.execute("UPDATE folders SET jmap_id = 'mailbox-a'", [])?;
                repo::messages::await_relink(conn, 1, None)?;
                repo::messages::content_progress_since(conn, 1, None)
            })
            .await
            .unwrap();
        assert_eq!((left_out.done, left_out.total, left_out.failed), (0, 0, 0));
        assert_eq!(waiting(status_for_account(&db, 1).await.unwrap()), None);
    }

    #[tokio::test]
    async fn background_planning_pages_are_shared_and_waiters_cancel_cleanly() {
        let first = reserve_background_plan_page().await;
        let second = reserve_background_plan_page().await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(10),
                reserve_background_plan_page()
            )
            .await
            .is_err()
        );
        // The worker must keep the slot after the parent releases its handle,
        // and dropping the round must abort the worker rather than detach it.
        let first = Arc::new(first);
        let worker_slot = Arc::clone(&first);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut workers = tokio::task::JoinSet::new();
        workers.spawn(async move {
            let _slot = worker_slot;
            started_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();
        drop(first);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(10),
                reserve_background_plan_page()
            )
            .await
            .is_err()
        );
        drop(workers);
        let third = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reserve_background_plan_page(),
        )
        .await
        .unwrap();
        drop(second);
        drop(third);
    }

    #[tokio::test]
    async fn background_budget_is_shared_and_oversized_batches_run_alone() {
        let permit = reserve_background_body_bytes(u64::MAX).await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(10),
                reserve_background_body_bytes(1)
            )
            .await
            .is_err()
        );
        drop(permit);
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reserve_background_body_bytes(16 * 1024 * 1024),
        )
        .await
        .unwrap();
        drop(permit);
    }

    fn item(id: i64, size: u32) -> PlannedBodyFetch {
        PlannedBodyFetch {
            message_id: id,
            uid: id as u32,
            plan: crate::mime::MimePlan {
                version: crate::mime::MIME_PLAN_VERSION,
                text_sections: vec![crate::mime::PlannedTextSection {
                    section: "1".into(),
                    kind: crate::mime::TextSectionKind::Plain,
                    mime_type: "text/plain".into(),
                    charset: Some("utf-8".into()),
                    transfer_encoding: "8bit".into(),
                    size,
                    message: None,
                    whole_body: true,
                }],
                attachments: Vec::new(),
                messages: Vec::new(),
            },
            country: None,
        }
    }

    /// A sync meets a draft edited here again, as after a move whose new UID
    /// the server didn't tell: the files the user took out stay out.
    #[test]
    fn the_files_of_a_draft_edited_here_do_not_come_back() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, id) =
            crate::db::testutil::seed_message(&conn, "me@mail.example", "Plans", false);
        let mut plan = item(id, 10).plan;
        plan.attachments.push(crate::mime::PlannedAttachment {
            section: "2".into(),
            filename: Some("report.pdf".into()),
            mime_type: "application/pdf".into(),
            size: 9,
            content_id: None,
            is_inline: false,
            transfer_encoding: "base64".into(),
            message: None,
            whole_body: false,
        });
        let files = |conn: &rusqlite::Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM attachments", [], |row| row.get(0))
                .unwrap()
        };
        conn.execute("UPDATE messages SET is_draft = 1, body_state = 'none'", [])
            .unwrap();
        store_known_plan(&conn, id, Some(thread_id), &plan).unwrap();
        assert_eq!(files(&conn), 1);
        // Its body came, and a save replaced it.
        conn.execute("UPDATE messages SET body_state = 'cached'", [])
            .unwrap();
        conn.execute("DELETE FROM attachments", []).unwrap();
        store_known_plan(&conn, id, Some(thread_id), &plan).unwrap();
        assert_eq!(files(&conn), 0);
    }

    #[test]
    fn batch_packing_uses_two_fetches_for_three_hundred_small_messages() {
        let items = (1..=300).map(|id| item(id, 1_000)).collect();
        let batches = selective_fetch_batches(items, MAX_SELECTIVE_BATCH_BYTES);
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [200, 100]);
    }

    #[test]
    fn batch_packing_honors_bytes_and_keeps_oversized_singletons() {
        let batches = selective_fetch_batches(vec![item(1, 40), item(2, 40), item(3, 40)], 100);
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);

        let batches = selective_fetch_batches(vec![item(1, 120), item(2, 10)], 100);
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1]);
    }

    #[test]
    fn background_row_guard_rejects_stale_location_and_state() {
        let current = CurrentBodyRow {
            folder_id: Some(7),
            uid: Some(42),
            body_state: "none".into(),
        };
        assert!(is_current_background_row(&current, 7, 42));

        for stale in [
            CurrentBodyRow {
                folder_id: Some(8),
                ..current_body_row_copy(&current)
            },
            CurrentBodyRow {
                uid: Some(43),
                ..current_body_row_copy(&current)
            },
            CurrentBodyRow {
                body_state: "fetching".into(),
                ..current_body_row_copy(&current)
            },
            CurrentBodyRow {
                body_state: "cached".into(),
                ..current_body_row_copy(&current)
            },
        ] {
            assert!(!is_current_background_row(&stale, 7, 42));
        }
    }

    fn current_body_row_copy(row: &CurrentBodyRow) -> CurrentBodyRow {
        CurrentBodyRow {
            folder_id: row.folder_id,
            uid: row.uid,
            body_state: row.body_state.clone(),
        }
    }

    #[test]
    fn only_protocol_transport_errors_request_reconnect() {
        assert!(matches!(
            classify_body_chunk_error(CoreError::Imap("protocol".into())),
            BodyChunkError::Reconnect(_)
        ));
        assert!(matches!(
            classify_body_chunk_error(CoreError::Network("transport".into())),
            BodyChunkError::Reconnect(_)
        ));
        assert!(matches!(
            classify_body_chunk_error(CoreError::Offline),
            BodyChunkError::Reconnect(_)
        ));
        assert!(matches!(
            classify_body_chunk_error(CoreError::Other("join failure".into())),
            BodyChunkError::Fatal(_)
        ));
        assert!(matches!(
            classify_body_chunk_error(CoreError::Mime("decode failure".into())),
            BodyChunkError::Fatal(_)
        ));
    }
}

/// Background body backfill. Waits for a nudge from the sync actor (headers
/// just landed), a write to the store once nothing was missing ([`Rest`]) or a
/// periodic backstop tick, then drains every missing body for the account with
/// up to BODY_POOL_CONNS concurrent IMAP connections.
/// Runs beside the main actor, so folder/header sync, IDLE, and offline
/// actions never wait behind bulk body downloads. Exits when the account
/// handle is dropped (the nudge channel closes).
async fn run_backfill_pool(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<()>,
    mut settings_rx: watch::Receiver<crate::models::AccountSettings>,
) {
    let account_id = config.id;
    let mut writes = ctx.db.writes();
    let mut rest = Rest::Minute;
    loop {
        if !rest.over(&mut rx, &mut settings_rx, &mut writes).await {
            return; // channel closed: account removed / shutdown
        }
        rest = Rest::Minute;
        // Coalesce nudges that piled up while the previous drain ran.
        while rx.try_recv().is_ok() {}
        // While the server asks to wait, or refused the account's sign-in,
        // downloads wait too.
        let pace = ctx.pace.account(account_id);
        if pace.paused().is_some() || pace.waits_to_sign_in() {
            continue;
        }
        writes.mark_unchanged();
        match drain_missing_bodies(&ctx, &config, &mut settings_rx).await {
            Ok(left) => rest = left,
            Err(e) => tracing::warn!(account_id, error = %e, "body backfill: drain failed"),
        }
    }
}

/// A connection for message bodies that one round leaves to the next, with its
/// place among the account's background connections.
struct BodyConnection {
    session: Session,
    permit: BulkPermit,
    /// The folder that is still open on it, if its next UID is known.
    selected: Option<OpenFolder>,
}

/// The folder that is open on a connection.
struct OpenFolder {
    name: String,
    uid_validity: Option<i64>,
    /// The next UID when it was opened. The server may not show mail from
    /// there on until the folder is opened again.
    uid_next: Option<i64>,
}

impl OpenFolder {
    fn has(&self, chunk: &BodyChunk) -> bool {
        self.name == chunk.folder_name
            && self.uid_validity == chunk.uid_validity
            && self
                .uid_next
                .is_none_or(|next| chunk.items.iter().all(|(_, uid)| *uid < next))
    }
}

impl BodyConnection {
    async fn sign_off(self) {
        imap::logout(self.session).await;
        drop(self.permit);
    }
}

async fn sign_off_all(connections: &mut Vec<BodyConnection>) {
    futures::future::join_all(connections.drain(..).map(BodyConnection::sign_off)).await;
}

/// [`download_missing_bodies`], and sign off from what it leaves open.
async fn drain_missing_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    settings_rx: &mut watch::Receiver<crate::models::AccountSettings>,
) -> Result<Rest> {
    let mut kept = Vec::new();
    let result = download_missing_bodies(ctx, config, settings_rx, &mut kept).await;
    sign_off_all(&mut kept).await;
    result
}

/// Fetch ALL missing bodies for the account, inbox first, by handing
/// folder-grouped chunks to a shared queue serviced by up to BODY_POOL_CONNS
/// parallel connections. Loops until a scan finds nothing left; bails out when
/// a full round makes no forward progress (server unreachable, or every
/// remaining UID vanished) so it can't spin - the next nudge or backstop tick
/// retries. `kept` has the connections open between two rounds. Returns how
/// long to rest before the next look.
async fn download_missing_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    settings_rx: &mut watch::Receiver<crate::models::AccountSettings>,
    kept: &mut Vec<BodyConnection>,
) -> Result<Rest> {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::sync::atomic::{AtomicU64, Ordering};

    let account_id = config.id;
    let pace = ctx.pace.account(account_id);
    let mut did_work = false;
    let mut cursors: HashMap<i64, (i64, i64)> = HashMap::new();
    let mut exhausted = HashSet::new();
    let mut pass_persisted = 0u64;
    let mut pass_had_chunks = false;
    // Held from the first body to download until this returns.
    let mut under_way = None;
    let mut bulk_writes = None;

    // Most ticks find nothing to download, which one read tells.
    let mail_history = current_settings(ctx, account_id, settings_rx)
        .await
        .mail_history;
    let cutoff_ms = mail_history.cutoff_ms_at(now_ms());
    let text_waits = ctx
        .db
        .read(move |conn| repo::messages::text_waits_since(conn, account_id, cutoff_ms))
        .await?;
    if !text_waits {
        return Ok(Rest::UntilChanged { retry_at: None });
    }

    loop {
        // Hold one shared page slot through worker completion. This bounds
        // queued IDs across accounts and always takes the planning permit
        // before any worker can take the body-byte permit.
        let plan_page = match background_plan_pages().try_acquire_owned() {
            Ok(page) if !settings_rx.has_changed().unwrap_or(true) => page,
            page => {
                // No connection stays open while other accounts have their
                // turn, or into other settings.
                sign_off_all(kept).await;
                match page {
                    Ok(page) => page,
                    Err(_) => reserve_background_plan_page().await,
                }
            }
        };
        let plan_page = Arc::new(plan_page);
        let AccountSettings {
            mail_history,
            download,
            unsynced_folders: unsynced,
            ..
        } = current_settings(ctx, account_id, settings_rx).await;
        // Only the headers are wanted, or the device waits for an unmetered
        // connection: messages download when they're opened (#253).
        if download == crate::models::DownloadPolicy::Headers {
            return Ok(Rest::UntilChanged { retry_at: None });
        }
        if ctx.metered.downloads_wait() {
            return Ok(Rest::Minute);
        }
        let cutoff_ms = mail_history.cutoff_ms_at(now_ms());
        let folders = ctx
            .db
            .read(move |conn| repo::folders::list(conn, Some(account_id)))
            .await?;
        // Nor do the folders this device leaves out of its sync (#253).
        let mut ordered: Vec<&Folder> = folders
            .iter()
            .filter(|folder| folder.selectable && repo::folders::syncs(folder, &unsynced))
            .collect();
        ordered.sort_by_key(|f| match f.role.as_deref() {
            Some(roles::INBOX) => 0,
            Some(roles::SENT) => 1,
            _ => 2,
        });

        let mut chunks: VecDeque<BodyChunk> = VecDeque::new();
        for folder in ordered {
            if folder.role.as_deref() == Some(roles::ALL) {
                continue;
            }
            if exhausted.contains(&folder.id) {
                continue;
            }
            let fid = folder.id;
            let cursor = cursors.get(&fid).copied();
            let missing = ctx
                .db
                .read(move |conn| {
                    repo::messages::missing_bodies_page_since(
                        conn,
                        fid,
                        BODY_PLAN_PAGE,
                        cutoff_ms,
                        cursor,
                    )
                })
                .await?;
            if let Some(&(id, _, date)) = missing.last() {
                cursors.insert(fid, (date, id));
            }
            if missing.len() < BODY_PLAN_PAGE as usize {
                exhausted.insert(fid);
            }
            let missing: Vec<(i64, i64)> = missing
                .into_iter()
                .map(|(mid, uid, _)| (mid, uid))
                .collect();
            for chunk in missing.chunks(BODY_FETCH_CHUNK) {
                chunks.push_back(BodyChunk {
                    folder_id: folder.id,
                    folder_name: folder.path.clone(),
                    uid_validity: folder.uidvalidity,
                    items: chunk.to_vec(),
                });
            }
            if !chunks.is_empty() {
                // One page at a time across the account, including folders
                // that would otherwise accumulate behind an active inbox.
                break;
            }
        }

        if chunks.is_empty() {
            if pass_persisted > 0 {
                cursors.clear();
                exhausted.clear();
                pass_persisted = 0;
                pass_had_chunks = false;
                continue;
            }
            if pass_had_chunks {
                return Err(CoreError::Imap(
                    "body backfill made no progress; will retry".into(),
                ));
            }
            if did_work {
                tracing::info!(account_id, "body backfill: drained");
            }
            return Ok(Rest::Minute);
        }
        did_work = true;
        under_way.get_or_insert_with(|| ctx.pace.start_body_download());
        bulk_writes.get_or_insert_with(|| ctx.db.bulk_writes());
        pass_had_chunks = true;
        tracing::debug!(
            account_id,
            chunks = chunks.len(),
            "body backfill: starting round"
        );

        // Fan the queue out to a pool of connections. Each worker owns its own
        // session and pops chunks until the queue is empty or its connection
        // breaks, so a slow chunk never stalls the others. Office 365 throttles
        // concurrent IMAP FETCH streams hard (it resets extra connections), so
        // it gets a smaller pool - more workers there just die and burn
        // reconnect round-trips.
        let cap = match config.provider {
            Provider::Microsoft => 1,
            _ => BODY_POOL_CONNS,
        };
        // Nor more than the server lets the account open: one that waits for
        // the place of another would only make that one sign off.
        let workers = cap.min(chunks.len()).min(pace.bulk_allowed());
        let texts: usize = chunks.iter().map(|chunk| chunk.items.len()).sum();
        let traffic = if texts >= workers * TEXTS_WORTH_PACKING {
            Traffic::Bulk
        } else {
            Traffic::Little
        };
        let queue = Arc::new(tokio::sync::Mutex::new(chunks));
        let persisted = Arc::new(AtomicU64::new(0));
        // Dropping this set on account removal aborts its workers instead of
        // detaching them from the round's planning guard.
        let mut handles = tokio::task::JoinSet::new();
        let mut connections = std::mem::take(kept);
        let used = if pace.bulk_wanted() { 0 } else { workers };
        sign_off_all(&mut connections.split_off(used.min(connections.len()))).await;
        for _ in 0..workers {
            let connection = connections.pop();
            let plan_page = Arc::clone(&plan_page);
            let worker_ctx = ctx.clone();
            let worker_config = config.clone();
            let worker_queue = queue.clone();
            let worker_persisted = persisted.clone();
            let worker_settings = settings_rx.clone();
            handles.spawn(crate::net::timeouts::inherit(async move {
                let _plan_page = plan_page;
                body_worker(
                    worker_ctx,
                    worker_config,
                    connection,
                    traffic,
                    worker_queue,
                    worker_persisted,
                    worker_settings,
                )
                .await
            }));
        }
        let mut worker_error = None;
        loop {
            let result = tokio::select! {
                result = handles.join_next() => result,
                // A worker that is done early holds up nothing else.
                () = pace.until_bulk_wanted(), if !kept.is_empty() => {
                    sign_off_all(kept).await;
                    continue;
                }
            };
            let Some(result) = result else { break };
            match result {
                Ok(Ok(connection)) => kept.extend(connection),
                Ok(Err(error)) => {
                    if worker_error.is_none() {
                        worker_error = Some(error);
                    }
                }
                Err(error) => {
                    if worker_error.is_none() {
                        worker_error = Some(CoreError::Other(format!(
                            "body worker task failed: {error}"
                        )));
                    }
                }
            }
        }
        if let Some(error) = worker_error {
            return Err(error);
        }
        let round_persisted = persisted.load(Ordering::Relaxed);
        pass_persisted += round_persisted;
        // Continue from each folder's cursor, then re-scan after a productive
        // full pass so headers that landed meanwhile are picked up too.
    }
}

/// One backfill-pool connection: pops chunks off the shared queue until it is
/// empty or the connection breaks. On error the chunk goes back on the queue
/// for the surviving workers (or the next round). It goes on with `connection`,
/// which the round before left, and returns its own for the next one, unless
/// something else waits for its place or something went wrong on the way.
async fn body_worker(
    ctx: SyncCtx,
    config: AccountConfig,
    connection: Option<BodyConnection>,
    traffic: Traffic,
    queue: Arc<tokio::sync::Mutex<std::collections::VecDeque<BodyChunk>>>,
    persisted: Arc<std::sync::atomic::AtomicU64>,
    settings_rx: watch::Receiver<crate::models::AccountSettings>,
) -> Result<Option<BodyConnection>> {
    let account_id = config.id;
    let pace = ctx.pace.account(account_id);
    let (session, permit, mut selected) = match connection {
        Some(connection) => (
            Some(connection.session),
            connection.permit,
            connection.selected,
        ),
        None => (None, pace.bulk().await, None),
    };
    if let Some(pause) = pace.paused() {
        if let Some(session) = session {
            imap::logout(session).await;
        }
        return Err(CoreError::RateLimited {
            service: config.incoming_host.clone(),
            kind: crate::error::LimitKind::Requests,
            retry_after: None,
            detail: pause.reason,
        });
    }
    let mut session = match session {
        Some(session) => session,
        None => match connect_in_background(&ctx, &config, traffic).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(account_id, error = %e, "body worker: connect failed");
                note_limit(&ctx, account_id, &e);
                return Err(e);
            }
        },
    };
    let mut keep = true;
    // Whether the folder is open since the round before.
    let mut still_open = selected.is_some();
    loop {
        if settings_rx.has_changed().unwrap_or(false) {
            break;
        }
        let chunk = queue.lock().await.pop_front();
        let Some(chunk) = chunk else { break };
        let chunk_started = std::time::Instant::now();
        let mut fetched =
            fetch_body_chunk(&ctx, &config, &mut session, &mut selected, &chunk).await;
        if std::mem::take(&mut still_open)
            && matches!(
                fetched,
                Err(BodyChunkError::Reconnect(CoreError::ImapRefused(_)))
            )
        {
            // Some of the mail may have left the folder since, for which a
            // server can turn the whole request down (RFC 2180 section 4.1.2).
            selected = None;
            fetched = fetch_body_chunk(&ctx, &config, &mut session, &mut selected, &chunk).await;
        }
        match fetched {
            Ok(n) => {
                persisted.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                if n > 0 {
                    let elapsed = chunk_started.elapsed();
                    let rate = n as f64 / elapsed.as_secs_f64().max(0.001);
                    tracing::info!(
                        account_id,
                        cached = n,
                        elapsed_ms = elapsed.as_millis() as u64,
                        messages_per_second = rate,
                        "body backfill: selective batch cached"
                    );
                }
            }
            Err(BodyChunkError::Reconnect(error @ CoreError::RateLimited { .. })) => {
                // The chunk waits with the account; asking again now would
                // only count against it.
                tracing::warn!(account_id, error = %error, "body worker: the server asked to wait");
                note_limit(&ctx, account_id, &error);
                queue.lock().await.push_front(chunk);
                return Err(error);
            }
            Err(BodyChunkError::Reconnect(error)) => {
                tracing::warn!(account_id, error = %error, "body worker: IMAP chunk failed");
                keep = false;
                let mut retry = chunk;
                if retry.items.len() > 1 {
                    // A timeout or server-side response-size limit must not let
                    // one large batch block every sibling forever. Bisect,
                    // reconnect (the timed-out protocol stream is not safely
                    // reusable), and retry the two halves on a fresh session.
                    let right_items = retry.items.split_off(retry.items.len() / 2);
                    let right = BodyChunk {
                        folder_id: retry.folder_id,
                        folder_name: retry.folder_name.clone(),
                        uid_validity: retry.uid_validity,
                        items: right_items,
                    };
                    {
                        let mut pending = queue.lock().await;
                        pending.push_front(right);
                        pending.push_front(retry);
                    }
                    drop(session);
                    match connect_in_background(&ctx, &config, traffic).await {
                        Ok(fresh) => {
                            session = fresh;
                            selected = None;
                            continue;
                        }
                        Err(connect_error) => tracing::warn!(
                            account_id,
                            error = %connect_error,
                            "body worker: reconnect after batch split failed"
                        ),
                    }
                } else if matches!(error, CoreError::ImapParse(_)) {
                    let failures = retry
                        .items
                        .iter()
                        .map(|(message_id, _)| (*message_id, error.to_string()))
                        .collect();
                    record_content_failure_details(&ctx, failures).await?;
                    drop(session);
                    if queue.lock().await.is_empty() {
                        return Ok(None);
                    }
                    session = connect_in_background(&ctx, &config, traffic).await?;
                    selected = None;
                    continue;
                } else if matches!(error, CoreError::ImapRefused(_)) {
                    // A message the server won't send waits longer each time
                    // rather than coming first again and stopping every
                    // body after it (#968). This connection stops all the
                    // same, as a server turning every message down for a
                    // while would otherwise be asked for each one.
                    let failures = retry
                        .items
                        .iter()
                        .map(|(message_id, _)| (*message_id, error.to_string()))
                        .collect();
                    record_content_failure_details(&ctx, failures).await?;
                } else {
                    queue.lock().await.push_front(retry);
                }
                // A singleton failure waits for the next periodic retry rather
                // than spinning. Dropping the session closes it.
                return Err(error);
            }
            Err(BodyChunkError::Fatal(error)) => {
                tracing::warn!(
                    account_id,
                    error = %error,
                    "body worker: local batch failure; aborting drain without reconnect"
                );
                return Err(error);
            }
        }
    }
    let connection = BodyConnection {
        session,
        permit,
        selected: selected.filter(|folder| folder.uid_next.is_some()),
    };
    if keep && !settings_rx.has_changed().unwrap_or(true) && !pace.bulk_wanted() {
        return Ok(Some(connection));
    }
    connection.sign_off().await;
    Ok(None)
}

/// Fetch one chunk's bodies over `session` and persist them. Returns how many
/// bodies were cached. The keyset cursor advances past UIDs the server omits;
/// durable content failures postpone retry until the next backstop cycle.
async fn fetch_body_chunk(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    selected: &mut Option<OpenFolder>,
    chunk: &BodyChunk,
) -> std::result::Result<u64, BodyChunkError> {
    // The main actor can rename/reset a folder while this background queue is
    // waiting. Do not use a stale folder snapshot, especially across a
    // UIDVALIDITY reset where the same numeric UID can name different mail.
    let folder_is_current = ctx
        .db
        .read({
            let folder_id = chunk.folder_id;
            let folder_name = chunk.folder_name.clone();
            let uid_validity = chunk.uid_validity;
            move |conn| {
                Ok(repo::folders::get(conn, folder_id)?.is_some_and(|folder| {
                    folder.path == folder_name && folder.uidvalidity == uid_validity
                }))
            }
        })
        .await
        .map_err(BodyChunkError::Fatal)?;
    if !folder_is_current {
        return Ok(0);
    }

    if !selected.as_ref().is_some_and(|folder| folder.has(chunk)) {
        // Whatever was open is closed now: by this SELECT, or by its failure
        // (RFC 9051 6.3.2). Until it opens the chunk's folder, no chunk may
        // skip its own SELECT.
        *selected = None;
        let mailbox = match imap::select(session, &chunk.folder_name).await {
            Ok(mailbox) => mailbox,
            // Turned down, such as a folder renamed or deleted on the server:
            // none of the chunk can be read, and splitting it won't change
            // that. The main actor reads the folder list again.
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(
                    folder_id = chunk.folder_id,
                    folder = %chunk.folder_name,
                    %reply,
                    "body backfill: folder refused; skipping queued rows"
                );
                return Ok(0);
            }
            Err(error) => return Err(BodyChunkError::Reconnect(error)),
        };
        if mailbox.uid_validity != chunk.uid_validity {
            tracing::warn!(
                folder_id = chunk.folder_id,
                folder = %chunk.folder_name,
                queued_uidvalidity = ?chunk.uid_validity,
                selected_uidvalidity = ?mailbox.uid_validity,
                "body backfill: stale folder UIDVALIDITY; skipping queued rows"
            );
            return Ok(0);
        }
        *selected = Some(OpenFolder {
            name: chunk.folder_name.clone(),
            uid_validity: mailbox.uid_validity,
            uid_next: mailbox.uid_next,
        });
    }

    let (planned, mut failures) = prepare_body_fetches(ctx, session, chunk.folder_id, &chunk.items)
        .await
        .map_err(classify_body_chunk_error)?;
    let mut groups: std::collections::BTreeMap<
        Vec<crate::mime::PartLocation>,
        Vec<PlannedBodyFetch>,
    > = std::collections::BTreeMap::new();
    let mut receipts = Vec::new();
    for item in planned {
        if fetch_receipt_whole(&item.plan) {
            receipts.push(item);
            continue;
        }
        if item.plan.text_sections.is_empty() {
            failures.push((
                item.message_id,
                "BODYSTRUCTURE contains no readable text sections".into(),
            ));
            continue;
        }
        groups.entry(item.plan.text_parts()).or_default().push(item);
    }

    record_content_failure_details(ctx, failures)
        .await
        .map_err(BodyChunkError::Fatal)?;

    let mut cached = 0u64;
    for item in receipts {
        let Some(raw) = imap::fetch_full(session, item.uid)
            .await
            .map_err(BodyChunkError::Reconnect)?
        else {
            // Expunged since it was planned.
            continue;
        };
        let guard = SelectivePersistGuard::Background {
            folder_id: chunk.folder_id,
        };
        match persist_body(ctx, config, item.message_id, guard, item.uid, &raw).await {
            Ok(true) => cached += 1,
            Ok(false) => {}
            Err(error) => record_content_failure(ctx, item.message_id, &error).await,
        }
    }
    for (sections, items) in groups {
        let max_bytes = match config.provider {
            Provider::Microsoft => MAX_MICROSOFT_BATCH_BYTES,
            _ => MAX_SELECTIVE_BATCH_BYTES,
        };
        for batch in selective_fetch_batches(items, max_bytes) {
            // A priority reader, action, expunge, or UID reset may have changed
            // rows while plans were being discovered. Check again immediately
            // before constructing the UID set.
            let batch = revalidate_background_fetches(ctx, chunk.folder_id, batch)
                .await
                .map_err(BodyChunkError::Fatal)?;
            if batch.is_empty() {
                continue;
            }
            let memory_permit = reserve_background_body_bytes(
                batch
                    .iter()
                    .map(planned_text_bytes)
                    .fold(0u64, u64::saturating_add),
            )
            .await;
            let (decoded, memory_permit) =
                fetch_batch_texts(ctx, session, batch, &sections, memory_permit).await?;
            ctx.db.bulk_turn().await;
            cached += persist_selective_batch(
                ctx,
                config.id,
                SelectivePersistGuard::Background {
                    folder_id: chunk.folder_id,
                },
                decoded,
                Some(memory_permit),
            )
            .await
            .map_err(BodyChunkError::Fatal)?;
        }
    }
    Ok(cached)
}

/// Fetches the texts of `batch`, which are in the same `sections` of each
/// message, and reads them. Notes the ones that fail.
async fn fetch_batch_texts(
    ctx: &SyncCtx,
    session: &mut Session,
    batch: Vec<PlannedBodyFetch>,
    sections: &[crate::mime::PartLocation],
    memory_permit: tokio::sync::OwnedSemaphorePermit,
) -> std::result::Result<
    (
        Vec<DecodedSelectiveContent>,
        tokio::sync::OwnedSemaphorePermit,
    ),
    BodyChunkError,
> {
    let uids: Vec<u32> = batch.iter().map(|item| item.uid).collect();
    let fetched = imap::fetch_content_sections_batch(session, &uids, sections)
        .await
        .map_err(BodyChunkError::Reconnect)?;
    let mut by_uid: std::collections::HashMap<_, _> = fetched
        .into_iter()
        .map(|message| (message.uid, message.sections))
        .collect();
    let (decoded, batch_failures, memory_permit) = crate::tasks::spawn_blocking(move || {
        let mut decoded = Vec::with_capacity(batch.len());
        let mut failures = Vec::new();
        for item in batch {
            let message_id = item.message_id;
            match by_uid
                .remove(&item.uid)
                .ok_or_else(|| {
                    CoreError::Imap(format!(
                        "server omitted selective content for UID {}",
                        item.uid
                    ))
                })
                .and_then(|sections| decode_selective_content(item, sections))
            {
                Ok(content) => decoded.push(content),
                Err(error) => failures.push((message_id, error.to_string())),
            }
        }
        (decoded, failures, memory_permit)
    })
    .await
    .map_err(|error| {
        BodyChunkError::Fatal(CoreError::Other(format!(
            "content decode task failed: {error}"
        )))
    })?;
    record_content_failure_details(ctx, batch_failures)
        .await
        .map_err(BodyChunkError::Fatal)?;
    Ok((decoded, memory_permit))
}

/// Load persisted MIME plans in one DB call and discover legacy/null plans in
/// one lightweight BODYSTRUCTURE FETCH. Existing installations therefore avoid
/// two round trips per uncached message after migrating to selective caching.
async fn prepare_body_fetches(
    ctx: &SyncCtx,
    session: &mut Session,
    folder_id: i64,
    items: &[(i64, i64)],
) -> Result<(Vec<PlannedBodyFetch>, Vec<(i64, String)>)> {
    let rows = items.to_vec();
    let mut loaded = ctx
        .db
        .read(move |conn| {
            let mut result = Vec::with_capacity(rows.len());
            for (message_id, uid) in rows {
                let Some(current) = current_body_row(conn, message_id)? else {
                    continue;
                };
                // A priority reader, move, expunge, or UID reset may have
                // changed this message after the background queue was built.
                if !is_current_background_row(&current, folder_id, uid) {
                    continue;
                }
                result.push((
                    message_id,
                    uid,
                    repo::messages::mime_plan(conn, message_id)?,
                ));
            }
            Ok(result)
        })
        .await?;

    for (_, _, plan) in &mut loaded {
        if plan
            .as_ref()
            .is_some_and(|plan| plan.version != crate::mime::MIME_PLAN_VERSION)
        {
            *plan = None;
        }
    }

    let missing_uids: Vec<u32> = loaded
        .iter()
        .filter_map(|(_, uid, plan)| plan.is_none().then(|| u32::try_from(*uid).ok()).flatten())
        .collect();
    if !missing_uids.is_empty() {
        let discovered: std::collections::HashMap<u32, crate::mime::MimePlan> =
            imap::fetch_mime_plans_batch(session, &missing_uids)
                .await?
                .into_iter()
                .filter_map(|fetched| {
                    (fetched.plan.version == crate::mime::MIME_PLAN_VERSION)
                        .then_some((fetched.uid, fetched.plan))
                })
                .collect();

        let mut to_persist = Vec::new();
        for (message_id, uid, plan) in &mut loaded {
            if plan.is_none()
                && let Ok(uid) = u32::try_from(*uid)
                && let Some(value) = discovered.get(&uid)
            {
                *plan = Some(value.clone());
                to_persist.push((*message_id, i64::from(uid), value.clone()));
            }
        }
        if !to_persist.is_empty() {
            ctx.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    for (message_id, uid, plan) in to_persist {
                        let Some(current) = current_body_row(&tx, message_id)? else {
                            continue;
                        };
                        if !is_current_background_row(&current, folder_id, uid) {
                            continue;
                        }
                        repo::messages::set_mime_plan(&tx, message_id, Some(&plan))?;
                        repo::messages::upsert_planned_attachments(
                            &tx,
                            message_id,
                            &plan.attachments,
                        )?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
    }

    // Plan discovery is a network round trip. Re-check every row afterward so
    // moved, expunged, reset, or priority-claimed messages are silent skips.
    let (loaded, mut countries) = ctx
        .db
        .read(move |conn| {
            let mut countries = std::collections::HashMap::new();
            let mut current_rows = Vec::with_capacity(loaded.len());
            for (message_id, uid, plan) in loaded {
                let Some(current) = current_body_row(conn, message_id)? else {
                    continue;
                };
                if is_current_background_row(&current, folder_id, uid) {
                    if let Some(country) = repo::messages::sender_country(conn, message_id)? {
                        countries.insert(message_id, country);
                    }
                    current_rows.push((message_id, uid, plan));
                }
            }
            Ok((current_rows, countries))
        })
        .await?;

    let mut planned = Vec::with_capacity(loaded.len());
    let mut failures = Vec::new();
    for (message_id, uid, plan) in loaded {
        let Ok(uid) = u32::try_from(uid) else {
            failures.push((message_id, format!("invalid remote UID {uid}")));
            continue;
        };
        match plan {
            Some(plan) => planned.push(PlannedBodyFetch {
                message_id,
                uid,
                plan,
                country: countries.remove(&message_id),
            }),
            None => failures.push((
                message_id,
                format!("server did not provide BODYSTRUCTURE for UID {uid}"),
            )),
        }
    }
    Ok((planned, failures))
}

/// Drop rows whose remote location or ownership changed while MIME plans were
/// being loaded. Missing rows are normal during concurrent expunge cleanup.
async fn revalidate_background_fetches(
    ctx: &SyncCtx,
    folder_id: i64,
    items: Vec<PlannedBodyFetch>,
) -> Result<Vec<PlannedBodyFetch>> {
    ctx.db
        .read(move |conn| {
            let mut current_items = Vec::with_capacity(items.len());
            for item in items {
                let Some(current) = current_body_row(conn, item.message_id)? else {
                    continue;
                };
                if is_current_background_row(&current, folder_id, i64::from(item.uid)) {
                    current_items.push(item);
                }
            }
            Ok(current_items)
        })
        .await
}

/// Priority fetch of a single message body (user opened it).
async fn fetch_one_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    message_id: i64,
) -> Result<()> {
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("message".into()))?;
    if row.body_state == "cached" {
        return Ok(());
    }
    let (Some(folder_id), Some(uid)) = (row.folder_id, row.uid) else {
        return Ok(());
    };
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("folder".into()))?;
    select_folder_for_remote_read(ctx, session.as_mut().ok_or(CoreError::Offline)?, &folder)
        .await?;
    if !remote_location_is_current(ctx, message_id, folder_id, uid).await? {
        reset_bodies_none(ctx, std::iter::once(message_id)).await;
        return Ok(());
    }
    store_one_body(ctx, config, session, message_id, folder_id, uid as u32).await
}

async fn store_one_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    message_id: i64,
    folder_id: i64,
    uid: u32,
) -> Result<()> {
    fetch_selective_content(ctx, config, session, message_id, folder_id, uid, true).await
}

async fn record_content_failure(ctx: &SyncCtx, message_id: i64, error: &CoreError) {
    let _ = record_content_failure_details(ctx, vec![(message_id, error.to_string())]).await;
}

pub(crate) async fn record_content_failure_details(
    ctx: &SyncCtx,
    failures: Vec<(i64, String)>,
) -> Result<()> {
    if failures.is_empty() {
        return Ok(());
    }
    ctx.db
        .write(move |conn| record_content_failure_details_at(conn, failures, now_ms()))
        .await
}

fn record_content_failure_details_at(
    conn: &mut rusqlite::Connection,
    failures: Vec<(i64, String)>,
    now: i64,
) -> Result<()> {
    let tx = conn.transaction()?;
    for (message_id, detail) in failures {
        let Some(row) = current_body_row(&tx, message_id)? else {
            continue;
        };
        // A concurrent fetch may have succeeded while this failure was in flight.
        if row.body_state == "cached" {
            continue;
        }
        // The count excludes this failure: failures 1–5 wait one minute,
        // 6–20 wait fifteen minutes, and 21 onward wait a day. These deadlines
        // gate background work only; opening a message can still retry now.
        let attempts = repo::sync_failures::content_attempts(&tx, message_id)?;
        let delay = match attempts {
            0..=4 => 60_000,
            5..=19 => 15 * 60_000,
            _ => 24 * 60 * 60_000,
        };
        repo::sync_failures::record_content_at(&tx, message_id, Some(now + delay), &detail, now)?;
    }
    tx.commit()?;
    Ok(())
}

fn decode_selective_content(
    item: PlannedBodyFetch,
    fetched: Vec<imap::FetchedSection>,
) -> Result<DecodedSelectiveContent> {
    if item.plan.text_sections.is_empty() {
        return Err(CoreError::Mime(
            "BODYSTRUCTURE contains no readable text sections".into(),
        ));
    }
    let fetched_by_section: std::collections::HashMap<_, _> = fetched
        .into_iter()
        .map(|section| (section.section.clone(), section))
        .collect();
    let mut sections = Vec::new();
    let mut calendars = crate::mime::Calendars::default();
    for planned in &item.plan.text_sections {
        let Some(section) = fetched_by_section.get(&planned.section) else {
            // Outlook sends nothing for an empty part, so no text is missing.
            if planned.size == 0 {
                tracing::debug!(section = %planned.section, "empty text not sent");
                continue;
            }
            return Err(CoreError::Mime(format!(
                "server omitted planned MIME section {}",
                planned.section
            )));
        };
        // A calendar of another type than text/calendar is a file.
        let calendar = (planned.kind == crate::mime::TextSectionKind::Calendar).then(|| {
            crate::mime::calendar_part(&planned.mime_type, None)
                .unwrap_or(crate::mime::CalendarPart::File)
        });
        let decoded = match crate::mime::decode_planned_text_section(
            planned,
            &section.mime_header,
            &section.body,
            item.country.as_deref(),
        ) {
            Ok(decoded) => decoded,
            // A file that can't be decoded is no calendar, and leaves the
            // message readable.
            Err(error) if calendar == Some(crate::mime::CalendarPart::File) => {
                tracing::debug!(section = %planned.section, %error, "calendar file not decoded");
                continue;
            }
            Err(error) => return Err(error),
        };
        if let Some(calendar) = calendar {
            calendars.add(calendar, decoded.content);
            continue;
        }
        sections.push((planned.message, decoded));
    }
    let repaired = sections
        .iter()
        .any(|(_, section)| section.repaired.is_some())
        .then(|| SelectiveText::of(&item.plan, &sections, true));
    Ok(DecodedSelectiveContent {
        message_id: item.message_id,
        uid: item.uid,
        text: SelectiveText::of(&item.plan, &sections, false),
        repaired,
        plan: item.plan,
        calendar_parts: calendars.into_vec(),
    })
}

/// Keep a plan read from the message's BODYSTRUCTURE, with the files it
/// lists, unless the message moved while it was read.
async fn keep_discovered_plan(
    ctx: &SyncCtx,
    message_id: i64,
    folder_id: i64,
    uid: u32,
    plan: crate::mime::MimePlan,
) -> Result<()> {
    ctx.db
        .write(move |conn| {
            let Some(current) = current_body_row(conn, message_id)? else {
                return Ok(());
            };
            if current.folder_id != Some(folder_id) || current.uid != Some(i64::from(uid)) {
                return Ok(());
            }
            repo::messages::set_mime_plan(conn, message_id, Some(&plan))?;
            repo::messages::upsert_planned_attachments(conn, message_id, &plan.attachments)?;
            Ok(())
        })
        .await
}

/// Fetch only the MIME sections required to make a message readable and
/// searchable. Full raw MIME is a user-open fallback, and the form a small
/// read receipt arrives in; the background path never downloads attachment
/// bytes implicitly.
async fn fetch_selective_content(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    message_id: i64,
    folder_id: i64,
    uid: u32,
    allow_open_fallback: bool,
) -> Result<()> {
    let mut plan = ctx
        .db
        .read(move |conn| repo::messages::mime_plan(conn, message_id))
        .await?;

    // A newer schema may assign different semantics to these fields. Rebuild
    // an unsupported plan rather than interpreting it as version 1.
    if plan
        .as_ref()
        .is_some_and(|plan| plan.version != crate::mime::MIME_PLAN_VERSION)
    {
        plan = None;
    }

    if plan.is_none() {
        if !remote_location_is_current(ctx, message_id, folder_id, i64::from(uid)).await? {
            return Err(CoreError::NotFound(
                "message remote location changed before MIME-plan fetch".into(),
            ));
        }
        let plans = match imap::fetch_mime_plans_batch(
            session.as_mut().ok_or(CoreError::Offline)?,
            &[uid],
        )
        .await
        {
            Ok(plans) => plans,
            Err(error @ CoreError::ImapParse(_)) if allow_open_fallback => {
                tracing::warn!(message_id, error = %error, "MIME plan unavailable; retrying full message on a fresh session");
                reconnect_body_session(ctx, config, session, folder_id).await?;
                return fetch_full_open_fallback(
                    ctx,
                    config,
                    session.as_mut().ok_or(CoreError::Offline)?,
                    message_id,
                    folder_id,
                    uid,
                )
                .await;
            }
            Err(error) => return Err(error),
        };
        plan = plans
            .into_iter()
            .find(|fetched| fetched.uid == uid)
            .map(|fetched| fetched.plan);
        if let Some(discovered) = plan.as_ref() {
            keep_discovered_plan(ctx, message_id, folder_id, uid, discovered.clone()).await?;
        }
    }

    let Some(plan) = plan else {
        if allow_open_fallback {
            return fetch_full_open_fallback(
                ctx,
                config,
                session.as_mut().ok_or(CoreError::Offline)?,
                message_id,
                folder_id,
                uid,
            )
            .await;
        }
        return Err(CoreError::Mime(
            "server did not provide a usable BODYSTRUCTURE".into(),
        ));
    };
    if fetch_receipt_whole(&plan) {
        return fetch_full_open_fallback(
            ctx,
            config,
            session.as_mut().ok_or(CoreError::Offline)?,
            message_id,
            folder_id,
            uid,
        )
        .await;
    }

    // Keep persistence errors distinct: only selective protocol/decode
    // failures are eligible for the user-open full-MIME fallback.
    let selective = async {
        if !remote_location_is_current(ctx, message_id, folder_id, i64::from(uid)).await? {
            return Err(CoreError::NotFound(
                "message remote location changed before content fetch".into(),
            ));
        }
        let parts = plan.text_parts();
        let fetched =
            imap::fetch_content_sections(session.as_mut().ok_or(CoreError::Offline)?, uid, &parts)
                .await?;
        let country = ctx
            .db
            .read(move |conn| repo::messages::sender_country(conn, message_id))
            .await?;
        decode_selective_content(
            PlannedBodyFetch {
                message_id,
                uid,
                plan: plan.clone(),
                country,
            },
            fetched,
        )
    }
    .await;
    let content = match selective {
        Ok(content) => content,
        Err(error @ (CoreError::ImapParse(_) | CoreError::Mime(_))) if allow_open_fallback => {
            tracing::warn!(
                message_id,
                error = %error,
                "selective content unavailable; using explicit-open full MIME fallback"
            );
            if matches!(error, CoreError::ImapParse(_)) {
                reconnect_body_session(ctx, config, session, folder_id).await?;
            }
            return fetch_full_open_fallback(
                ctx,
                config,
                session.as_mut().ok_or(CoreError::Offline)?,
                message_id,
                folder_id,
                uid,
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    persist_selective_batch(
        ctx,
        config.id,
        SelectivePersistGuard::Priority { folder_id },
        vec![content],
        None,
    )
    .await
    .map(|_| ())
}

/// A parser failure can leave unread response bytes. Close the old socket
/// without LOGOUT, and verify the UID namespace before using its replacement.
async fn reconnect_body_session(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<Session>,
    folder_id: i64,
) -> Result<()> {
    drop(session.take());
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("folder".into()))?;
    let mut fresh = connect(ctx, config).await?;
    select_folder_for_remote_read(ctx, &mut fresh, &folder).await?;
    *session = Some(fresh);
    Ok(())
}

async fn fetch_full_open_fallback(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    message_id: i64,
    folder_id: i64,
    uid: u32,
) -> Result<()> {
    if !remote_location_is_current(ctx, message_id, folder_id, i64::from(uid)).await? {
        return Err(CoreError::NotFound(
            "message remote location changed before full content fetch".into(),
        ));
    }
    let size = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, message_id)?.and_then(|row| row.size)))
        .await?;
    if size.is_some_and(imap::too_large_to_fetch) {
        return Err(too_large_error());
    }
    let Some(raw) = imap::fetch_full(session, uid).await? else {
        return Err(CoreError::NotFound(format!("remote message UID {uid}")));
    };
    persist_body(
        ctx,
        config,
        message_id,
        SelectivePersistGuard::Priority { folder_id },
        uid,
        &raw,
    )
    .await
    .map(|_| ())
}

async fn persist_selective_batch(
    ctx: &SyncCtx,
    account_id: i64,
    guard: SelectivePersistGuard,
    contents: Vec<DecodedSelectiveContent>,
    memory_permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Result<u64> {
    if contents.is_empty() {
        return Ok(0);
    }
    let calendar_events: Vec<(i64, Vec<String>)> = contents
        .iter()
        .filter(|content| !content.calendar_parts.is_empty())
        .map(|content| (content.message_id, content.calendar_parts.clone()))
        .collect();
    let (thread_ids, count, fresh) = ctx
        .db
        .write(move |conn| {
            let _memory_permit = memory_permit;
            let tx = conn.transaction()?;
            let mut thread_ids = Vec::new();
            let mut fresh = Vec::new();
            let mut count = 0u64;
            let mut stored = Vec::new();
            for content in contents {
                let message_id = content.message_id;
                let Some(current) = current_body_row(&tx, message_id)? else {
                    continue;
                };
                if !can_persist_selective_content(&current, guard, content.uid) {
                    continue;
                }
                repo::messages::set_mime_plan(&tx, message_id, Some(&content.plan))?;
                repo::messages::upsert_planned_attachments(
                    &tx,
                    message_id,
                    &content.plan.attachments,
                )?;
                let repaired = repo::text_readings::is_repaired(&tx, message_id)?;
                let as_repaired = content.repaired.as_ref().unwrap_or(&content.text);
                let text = if repaired { as_repaired } else { &content.text };
                // Its header came first, and couldn't say which encoding it
                // is in.
                let mut header = None;
                let mut repairable = content.repaired.is_some();
                if let Some(held) = repo::text_readings::held_header(&tx, message_id)? {
                    let named =
                        crate::mime::parse_header_block_with(&held, content.text.encoding.as_ref());
                    let other = crate::mime::repaired_header_block(
                        &held,
                        as_repaired.encoding_shown.as_ref(),
                    );
                    if let (Ok(named), Ok(other)) = (named, other) {
                        repairable |= !other.reads_as(&named);
                        header = Some(if repaired { other } else { named });
                    }
                }
                if let Some(headers) = &header {
                    repo::text_readings::store_header(&tx, message_id, headers)?;
                }
                let own_header =
                    header.is_some() || repo::text_readings::has_own_header(&tx, message_id)?;
                repo::text_readings::note(
                    &tx,
                    message_id,
                    repo::text_readings::TextReading {
                        repairable,
                        repaired,
                        own_header,
                    },
                )?;
                repo::messages::store_body(
                    &tx,
                    message_id,
                    text.text_body.as_deref(),
                    text.html_body.as_deref(),
                    None,
                    content.plan.has_file_attachments(),
                    Some(&text.snippet),
                )?;
                if let Some(written) = &text.written {
                    repo::messages::store_written_body(&tx, message_id, written)?;
                }
                stored.push(message_id);
                let _ = repo::sync_failures::clear_content(&tx, message_id);
                // Rules that waited for this body go on (#238).
                if let Some(resumed) = crate::rules::resume(&tx, message_id)?
                    && resumed.announced
                {
                    fresh.push(resumed.thread_id);
                }
                if let Some(thread_id) =
                    repo::messages::get_row(&tx, message_id)?.and_then(|row| row.thread_id)
                    && !thread_ids.contains(&thread_id)
                {
                    thread_ids.push(thread_id);
                }
                count += 1;
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            repo::search::index_messages(&tx, stored)?;
            tx.commit()?;
            Ok((thread_ids, count, fresh))
        })
        .await?;
    super::ingest::store_calendar_events(
        ctx,
        account_id,
        calendar_events,
        super::ingest::Arrival::Received,
    )
    .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    if !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh,
        });
    }
    Ok(count)
}

/// Parse one already-fetched raw message, persist it to disk + DB, and notify
/// the UI. `guard` names the fetch it came from: a reader opening it, or the
/// background caching a read receipt whole.
async fn persist_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    message_id: i64,
    guard: SelectivePersistGuard,
    uid: u32,
    raw: &[u8],
) -> Result<bool> {
    // A server can send more than the size it gave for the message.
    if raw.len() > crate::MAX_CACHED_MESSAGE_BYTES {
        return Err(too_large_error());
    }
    let folder_id = guard.folder_id();
    if !remote_location_is_current(ctx, message_id, folder_id, i64::from(uid)).await? {
        return Ok(false);
    }
    // Include the guarded remote identity so a stale in-flight read can never
    // overwrite a newer location's raw cache file for the same local row.
    let path = crate::mail_files::write(
        &ctx.paths,
        config.id,
        &format!("{message_id}.{folder_id}.{uid}.eml"),
        raw,
        "IMAP message cache",
    )
    .await?;
    let path_str = path.to_string_lossy().to_string();

    let parsed = crate::mime::parse_message(raw)?;
    let calendar_events = super::ingest::calendar_parts(&parsed);
    let (persisted, thread_ids, fresh) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let Some(current) = current_body_row(&tx, message_id)? else {
                return Ok((false, Vec::new(), None));
            };
            if !can_persist_selective_content(&current, guard, uid) {
                return Ok((false, Vec::new(), None));
            }
            let mut thread_ids = super::ingest::store_body(&tx, message_id, &path_str, &parsed)?;
            let _ = repo::sync_failures::clear_content(&tx, message_id);
            // Rules that waited for this body go on (#238).
            let fresh = crate::rules::resume(&tx, message_id)?
                .filter(|resumed| resumed.announced)
                .map(|resumed| resumed.thread_id);
            let tid: Option<i64> =
                repo::messages::get_row(&tx, message_id)?.and_then(|r| r.thread_id);
            if let Some(tid) = tid {
                repo::threads::recompute(&tx, tid)?;
                if !thread_ids.contains(&tid) {
                    thread_ids.push(tid);
                }
            }
            tx.commit()?;
            Ok((true, thread_ids, fresh))
        })
        .await?;

    if !persisted {
        let _ = tokio::fs::remove_file(&path).await;
        return Ok(false);
    }
    super::ingest::store_calendar_events(
        ctx,
        config.id,
        vec![(message_id, calendar_events)],
        super::ingest::Arrival::Received,
    )
    .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    if let Some(thread_id) = fresh {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id: config.id,
            thread_ids: vec![thread_id],
        });
    }
    Ok(true)
}

#[cfg(all(test, desktop))]
#[path = "mime_recovery_tests.rs"]
mod mime_recovery_tests;

#[cfg(all(test, desktop))]
#[path = "sync_cycle_tests.rs"]
mod sync_cycle_tests;

#[cfg(all(test, desktop))]
#[path = "network_return_tests.rs"]
mod network_return_tests;

#[cfg(all(test, desktop))]
#[path = "before_waiting_tests.rs"]
mod before_waiting_tests;

#[cfg(all(test, desktop))]
#[path = "rest_tests.rs"]
mod rest_tests;

#[cfg(all(test, desktop))]
#[path = "shown_checks_tests.rs"]
mod shown_checks_tests;

#[cfg(test)]
mod sent_identity_tests {
    use super::*;
    use crate::queue::sent_tests::local_outgoing;

    #[tokio::test]
    async fn sent_sync_uses_submission_identity_and_never_subject_time() {
        for marker in ["", "X-Flectar-Submission-ID: submission@test.dev\r\n"] {
            let (_temp, core, config, action) = local_outgoing().await;
            let folder = core
                .db
                .read(|c| repo::folders::get(c, 1))
                .await
                .unwrap()
                .unwrap();
            let header = FetchedHeader {
                uid: 99, flags: Default::default(), internal_date_ms: Some(1000), size: Some(100),
                header_bytes: format!("Message-ID: <rewritten@server>\r\n{marker}Subject: Status\r\nFrom: me@test.dev\r\nTo: bob@test.dev\r\nDate: Thu, 1 Jan 1970 00:00:01 +0000\r\n\r\n").into_bytes(),
                has_attachments: false, mime_plan: None,
            };
            store_headers(
                &core.sync_ctx(),
                &config,
                &folder,
                vec![header.clone()],
                None,
                NewHeaders::Insert,
            )
            .await
            .unwrap();
            store_headers(
                &core.sync_ctx(),
                &config,
                &folder,
                vec![header],
                None,
                NewHeaders::Insert,
            )
            .await
            .unwrap();
            let id = action.message_id.unwrap();
            let (count, uid) = core
                .db
                .read(move |c| {
                    Ok((
                        c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                        repo::messages::get_row(c, id)?.unwrap().uid,
                    ))
                })
                .await
                .unwrap();
            assert_eq!(count, if marker.is_empty() { 2 } else { 1 });
            assert_eq!(uid, if marker.is_empty() { None } else { Some(99) });
        }
    }

    #[tokio::test]
    async fn sent_sync_can_arrive_before_smtp_completion() {
        let (_temp, core, config, action) = local_outgoing().await;
        let id = action.message_id.unwrap();
        core.db.write(move |c| {
            c.execute("INSERT INTO folders(id,account_id,path,role) VALUES (2,1,'Drafts','drafts')", [])?;
            c.execute("UPDATE messages SET is_outgoing=0, is_draft=1, folder_id=2, uid=12 WHERE id=?1", [id])?;
            c.execute("UPDATE pending_actions SET kind='send', state='inflight'", [])?;
            Ok(())
        }).await.unwrap();
        let folder = core
            .db
            .read(|c| repo::folders::get(c, 1))
            .await
            .unwrap()
            .unwrap();
        let header = FetchedHeader {
            uid: 99, flags: Default::default(), internal_date_ms: None, size: None,
            header_bytes: b"Message-ID: <rewritten@server>\r\nX-Flectar-Submission-ID: submission@test.dev\r\nSubject: Status\r\n\r\n".to_vec(),
            has_attachments: false, mime_plan: None,
        };
        store_headers(
            &core.sync_ctx(),
            &config,
            &folder,
            vec![header],
            None,
            NewHeaders::Insert,
        )
        .await
        .unwrap();
        let row = core
            .db
            .read(move |c| repo::messages::get_row(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.uid, Some(99));
        assert_eq!(row.folder_id, Some(1));
    }

    /// The server filed a copy of a message whose send ended without a
    /// confirmation. The copy shows in Sent as a message of its own, which is
    /// what a change to it and later syncs reach. The draft stays where it is,
    /// whether it is on the server or only here (#1621).
    #[tokio::test]
    async fn a_copy_in_sent_leaves_the_draft_of_a_send_that_may_be_out() {
        for draft_uid in [None, Some(12_i64)] {
            let (_temp, core, config, action) = local_outgoing().await;
            let draft = action.message_id.unwrap();
            core.db
                .write(move |c| {
                    c.execute(
                        "INSERT INTO folders(id,account_id,path,role) VALUES (2,1,'Drafts','drafts')",
                        [],
                    )?;
                    c.execute(
                        "UPDATE messages SET is_outgoing=0, is_draft=1, folder_id=2, uid=?2 WHERE id=?1",
                        rusqlite::params![draft, draft_uid],
                    )?;
                    c.execute("UPDATE pending_actions SET kind='send'", [])?;
                    repo::actions::fail_uncertain(c, action.id, "no reply")
                })
                .await
                .unwrap();
            let arrives = async |uid: u32| {
                let folder = core.db.read(|c| repo::folders::get(c, 1)).await.unwrap();
                let header = FetchedHeader {
                    uid,
                    flags: Default::default(),
                    internal_date_ms: None,
                    size: None,
                    header_bytes: b"Message-ID: <submission@test.dev>\r\nX-Flectar-Submission-ID: submission@test.dev\r\nSubject: Status\r\n\r\n".to_vec(),
                    has_attachments: false,
                    mime_plan: None,
                };
                store_headers(
                    &core.sync_ctx(),
                    &config,
                    &folder.unwrap(),
                    vec![header],
                    None,
                    NewHeaders::Insert,
                )
                .await
                .unwrap();
            };
            // Every message, as folder, UID and whether it is a draft.
            let stored = async || {
                core.db
                    .read(|c| {
                        let mut rows =
                            c.prepare("SELECT folder_id, uid, is_draft FROM messages ORDER BY id")?;
                        let rows = rows.query_map([], |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, Option<i64>>(1)?,
                                row.get::<_, bool>(2)?,
                            ))
                        })?;
                        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                    })
                    .await
                    .unwrap()
            };
            arrives(99).await;
            let kept = (2, draft_uid, true);
            assert_eq!(stored().await, [kept, (1, Some(99), false)]);
            let copy = core
                .db
                .read(|c| repo::messages::by_message_id(c, 1, "submission@test.dev"))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(copy.id, draft);

            // The next sync, and one after the server numbered Sent anew.
            arrives(99).await;
            assert_eq!(stored().await, [kept, (1, Some(99), false)]);
            let copy = copy.id;
            core.db
                .write(move |c| {
                    c.execute(
                        "UPDATE messages SET uid=NULL, relink_pending=1 WHERE id=?1",
                        [copy],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            arrives(7).await;
            assert_eq!(stored().await, [kept, (1, Some(7), false)]);
        }
    }

    /// Sent is folder 1, Drafts is folder 2, and the Inbox is folder 3.
    struct MayBeOut {
        _temp: tempfile::TempDir,
        core: crate::Core,
        config: AccountConfig,
        send: i64,
        draft: i64,
    }

    impl MayBeOut {
        /// A draft whose message was handed to the server, and whose send is
        /// still under way.
        async fn sending(draft_uid: Option<i64>) -> Self {
            let (_temp, core, config, action) = local_outgoing().await;
            let (send, draft) = (action.id, action.message_id.unwrap());
            core.db
                .write(move |c| {
                    c.execute(
                        "INSERT INTO folders(id,account_id,path,role)
                         VALUES (2,1,'Drafts','drafts'), (3,1,'INBOX','inbox')",
                        [],
                    )?;
                    c.execute(
                        "UPDATE messages SET is_outgoing=0, is_draft=1, folder_id=2, uid=?2, date=50
                         WHERE id=?1",
                        rusqlite::params![draft, draft_uid],
                    )?;
                    c.execute(
                        "UPDATE pending_actions SET kind='send', state='inflight'",
                        [],
                    )?;
                    repo::sent_drafts::note_started(c, send)?;
                    repo::actions::note_end_of_data(c, send)
                })
                .await
                .unwrap();
            Self {
                _temp,
                core,
                config,
                send,
                draft,
            }
        }

        /// The app starts again before the server's reply came.
        async fn stopped(&self) {
            self.core
                .db
                .write(|c| repo::actions::recover_inflight(c))
                .await
                .unwrap();
        }

        async fn copy_arrives(&self) {
            self.copy_arrives_in(1).await;
        }

        async fn copy_arrives_in(&self, folder: i64) {
            let folder = self
                .core
                .db
                .read(move |c| repo::folders::get(c, folder))
                .await;
            let header = FetchedHeader {
                uid: 99,
                flags: Default::default(),
                internal_date_ms: None,
                size: None,
                header_bytes: b"Message-ID: <submission@test.dev>\r\nSubject: Status\r\n\r\n"
                    .to_vec(),
                has_attachments: false,
                mime_plan: None,
            };
            store_headers(
                &self.core.sync_ctx(),
                &self.config,
                &folder.unwrap().unwrap(),
                vec![header],
                None,
                NewHeaders::Insert,
            )
            .await
            .unwrap();
        }

        async fn end_sends(&self) -> Vec<i64> {
            queue::arrived::end_sends(&self.core.sync_ctx(), 1).await
        }

        /// Every message, as folder, UID and whether it is a draft.
        async fn stored(&self) -> Vec<(i64, Option<i64>, bool)> {
            self.core
                .db
                .read(|c| {
                    let mut rows =
                        c.prepare("SELECT folder_id, uid, is_draft FROM messages ORDER BY id")?;
                    let rows =
                        rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
                .unwrap()
        }

        /// The state of the send, and how many the user is to be told of.
        async fn state(&self) -> (String, usize) {
            let send = self.send;
            self.core
                .db
                .read(move |c| {
                    Ok((
                        repo::actions::get(c, send)?.unwrap().state,
                        repo::actions::untold_uncertain_sends(c)?.len(),
                    ))
                })
                .await
                .unwrap()
        }

        /// Every queued action, as kind and state, and how many sends the
        /// user is to be told of.
        async fn actions(&self) -> (Vec<(String, String)>, usize) {
            self.core
                .db
                .read(|c| {
                    let mut rows =
                        c.prepare("SELECT kind, state FROM pending_actions ORDER BY id")?;
                    let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                    Ok((
                        rows.collect::<rusqlite::Result<Vec<_>>>()?,
                        repo::actions::untold_uncertain_sends(c)?.len(),
                    ))
                })
                .await
                .unwrap()
        }

        async fn assert_sent(&self) {
            assert_eq!(self.stored().await, [(1, Some(99), false)]);
            assert_eq!(
                self.actions().await,
                (vec![("send".into(), "done".into())], 0)
            );
        }

        async fn assert_may_be_out(&self) {
            let kept = [(2, None, true), (1, Some(99), false)];
            assert_eq!(self.stored().await, kept);
            assert_eq!(self.state().await, ("failed".into(), 1));
        }
    }

    /// A copy in Sent proves that the message went out, so its draft goes as
    /// after any send, and the send ends (#1621).
    #[tokio::test]
    async fn a_copy_in_sent_ends_a_send_that_may_be_out() {
        for draft_uid in [None, Some(12)] {
            let mail = MayBeOut::sending(draft_uid).await;
            mail.stopped().await;
            assert_eq!(mail.state().await.1, 1);
            let mut events = mail.core.bus.subscribe();
            mail.copy_arrives().await;
            mail.assert_sent().await;
            let mut told = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let CoreEvent::ActionState {
                    action_id, state, ..
                } = event
                {
                    told.push((action_id, state));
                }
            }
            assert_eq!(told, [(mail.send, "done".to_owned())]);
            assert!(mail.end_sends().await.is_empty());
        }
    }

    /// The copy arrives while the send still waits for the server's reply,
    /// which then never comes. The draft is the copy by then.
    #[tokio::test]
    async fn a_copy_that_came_before_its_send_ended_ends_it_too() {
        for undo_waits in [false, true] {
            let mail = MayBeOut::sending(None).await;
            // As Undo does while the message can be taken back.
            let _files = undo_waits.then(|| mail.core.hold_draft_files(mail.draft));
            mail.copy_arrives().await;
            assert_eq!(mail.stored().await, [(1, Some(99), true)]);
            assert!(mail.end_sends().await.is_empty());
            mail.stopped().await;
            assert_eq!(mail.end_sends().await, [mail.send]);
            mail.assert_sent().await;
            let draft = mail.draft;
            let sent = mail
                .core
                .db
                .read(move |c| {
                    let sql = "SELECT is_outgoing FROM messages WHERE id = ?1";
                    Ok(c.query_row(sql, [draft], |row| row.get::<_, bool>(0))?)
                })
                .await;
            assert!(sent.unwrap());
        }
    }

    /// The server's own draft goes too, whether its row took the place of the
    /// copy or not.
    #[tokio::test]
    async fn a_copy_in_sent_takes_the_servers_draft_along() {
        for during_the_send in [false, true] {
            let mail = MayBeOut::sending(Some(12)).await;
            let there = serde_json::json!({ "places": [], "size": 100 });
            let (send, noted) = (mail.send, there.clone());
            let note = mail
                .core
                .db
                .write(move |c| repo::sent_drafts::note_imap_draft(c, send, Some(noted)));
            note.await.unwrap();
            if during_the_send {
                mail.copy_arrives().await;
                mail.stopped().await;
                assert_eq!(mail.end_sends().await, [send]);
            } else {
                mail.stopped().await;
                mail.copy_arrives().await;
            }
            let queued = mail.core.db.read(|c| {
                let sql = "SELECT payload FROM pending_actions WHERE kind = 'delete_draft'";
                Ok(c.query_row(sql, [], |row| row.get::<_, String>(0))?)
            });
            let queued: serde_json::Value = serde_json::from_str(&queued.await.unwrap()).unwrap();
            assert_eq!(queued, there, "{during_the_send}");
        }
    }

    #[tokio::test]
    async fn a_copy_in_sent_leaves_a_draft_that_changed() {
        let mail = MayBeOut::sending(None).await;
        mail.stopped().await;
        let draft = mail.draft;
        let changed = mail.core.db.write(move |c| {
            c.execute("UPDATE messages SET subject = 'New' WHERE id = ?1", [draft])?;
            Ok(())
        });
        changed.await.unwrap();
        mail.copy_arrives().await;
        mail.assert_may_be_out().await;
    }

    #[tokio::test]
    async fn a_copy_in_sent_leaves_a_draft_that_is_open() {
        let mail = MayBeOut::sending(None).await;
        mail.stopped().await;
        let open = mail.core.hold_draft(mail.draft);
        mail.copy_arrives().await;
        mail.assert_may_be_out().await;
        // Closed as it was, it goes with the next look at Sent.
        drop(open);
        assert_eq!(mail.end_sends().await, [mail.send]);
        mail.assert_sent().await;
    }

    /// The draft was changed and sent again. The copy is of the version before.
    #[tokio::test]
    async fn a_copy_in_sent_leaves_a_draft_sent_in_another_version() {
        let mail = MayBeOut::sending(None).await;
        mail.stopped().await;
        let (send, draft) = (mail.send, mail.draft);
        let again = mail.core.db.write(move |c| {
            c.execute("UPDATE messages SET subject = 'New' WHERE id = ?1", [draft])?;
            repo::sent_drafts::renew_if_changed(c, draft)?;
            c.execute(
                "UPDATE messages SET message_id = 'new@test.dev' WHERE id = ?1",
                [draft],
            )?;
            let payload = serde_json::json!({ "draftId": draft });
            repo::actions::queue_send_again(c, send, 0, &payload)?;
            repo::actions::claim(c, send)?.unwrap();
            repo::actions::note_end_of_data(c, send)
        });
        again.await.unwrap();
        mail.stopped().await;
        mail.copy_arrives().await;
        mail.assert_may_be_out().await;
    }

    /// Another app moves the draft to Trash while it is sent. That copy is no
    /// proof that the message went out.
    #[tokio::test]
    async fn a_copy_in_trash_leaves_the_draft() {
        for draft_uid in [None, Some(12)] {
            let mail = MayBeOut::sending(draft_uid).await;
            let trash = mail.core.db.write(|c| {
                c.execute(
                    "INSERT INTO folders(id,account_id,path,role) VALUES (4,1,'Trash','trash')",
                    [],
                )?;
                Ok(())
            });
            trash.await.unwrap();
            mail.copy_arrives_in(4).await;
            mail.stopped().await;
            assert!(mail.end_sends().await.is_empty(), "{draft_uid:?}");
            let stored = mail.stored().await;
            assert!(
                stored.iter().all(|(_, _, is_draft)| *is_draft),
                "{stored:?}"
            );
            assert_eq!(mail.state().await.0, "failed");
        }
    }

    /// A message to oneself shows in the Inbox first. Its draft becomes the
    /// message in Sent.
    #[tokio::test]
    async fn a_copy_in_the_inbox_ends_a_send_that_may_be_out() {
        let mail = MayBeOut::sending(None).await;
        mail.stopped().await;
        mail.copy_arrives_in(3).await;
        let both = [(1, None, false), (3, Some(99), false)];
        assert_eq!(mail.stored().await, both);
        assert_eq!(mail.state().await, ("done".into(), 0));

        // During the send, whether the draft is on the server too or not.
        for draft_uid in [None, Some(12)] {
            let mail = MayBeOut::sending(draft_uid).await;
            mail.copy_arrives_in(3).await;
            mail.stopped().await;
            assert_eq!(mail.end_sends().await, [mail.send]);
            assert_eq!(mail.stored().await, [(1, None, false)]);
            assert_eq!(mail.state().await, ("done".into(), 0));
        }
    }
}

#[cfg(test)]
mod body_failure_tests {
    use super::*;
    use crate::sync::body_failures::testing;

    /// A body IMAP can't download while its server can't be reached is
    /// released as unreachable, and the reader is told (#1116).
    #[tokio::test]
    async fn an_unreachable_imap_server_fails_the_body() {
        let mut fixture = testing::refused("imap", true).await;
        let requests = fixture.request();
        run_body_fetcher(fixture.ctx.clone(), fixture.config.clone(), requests).await;
        fixture.assert_failed(BodyFailure::Unreachable).await;
    }
}
