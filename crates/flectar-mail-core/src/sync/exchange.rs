//! Mail sync over Microsoft Graph or Exchange Web Services (#809).
//! First the folder tree under the root of the folders the user sees, with
//! the folders for each purpose found by their well-known ids, then the
//! changes in each folder, then the messages' bodies ahead of time. Changes
//! made here go to the server before and after each pass, and at once when
//! they're queued (see [`crate::sync::exchange_actions`]); sends go out
//! through the account's submission worker.
//!
//! Graph uses delta pages with immutable message IDs and inline properties.
//! EWS syncs folders and items as Microsoft describes in "Mailbox synchronization
//! and EWS in Exchange": SyncFolderHierarchy and SyncFolderItems with ids
//! alone, then GetFolder and GetItem for the properties, ten at a time, and
//! each page's sync state saved with what the page changed. Exchange gives
//! an item a new id when it moves to another folder, so a move reads as a
//! deletion in one folder and a new message in the other. Messages are never
//! matched by their Message-ID, which copies of one message share.
//!
//! A folder's first listing goes back to its first message, which takes long
//! in a large mailbox. Mail that comes in meanwhile isn't in it, so with Graph
//! each pass first reads the newest messages of a folder whose changes it is
//! still going through (see [`read_newest`]). The account then shows as up to
//! date while the older mail goes on coming, as with IMAP.
//!
//! With EWS, the server's streaming notifications start a pass of the
//! folders they name while the account's push setting is on (see
//! [`push`]).

mod ahead;
mod push;
mod search;
mod values;

use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::caldav::task::MailSession;
use crate::db::BulkWrites;
use crate::db::repo::{
    self,
    ews::{KeptMessage, PlacedFolder, Removed, SyncedFolder, TreeFolder},
};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::exchange::mail::{
    BATCH, Delta, Item, ItemChange, ItemKind, ItemPage, MAX_MESSAGE_BYTES, MessagePage,
    SYNC_ISSUES, WELL_KNOWN,
};
use crate::exchange::notifications::Changes;
use crate::exchange::{Client, Credentials, Endpoint, Problem, Tokens};
use crate::graph::mail::{Answer, BATCH_MOST, Mail, only_this_failed};
use crate::mime::{ParsedAttachment, ParsedBody};
use crate::models::{AccountConfig, AuthKind, DownloadPolicy, MailProtocol, now_ms, roles};
use crate::oauth::tokens::TokenProvider;
use crate::sync::body_failures::{self, BodyFailure};
use crate::sync::engine::{
    BodyFetch, FolderChecks, PauseEnd, PriorityFetchCmd, SyncCmd, SyncCtx, begin_pass, caught_up,
    check_interval, current_settings, note_limit, record_content_failure_details, set_state,
    set_state_error, showing_checks, store_end, stored_sync_interval, tell_caught_up, tell_state,
    wait_for_turn, wait_out_pause,
};
use crate::sync::ingest::{self, Delivery, Importer};
use crate::sync::{pacing, progress};
use crate::waiting::large_step;
use ahead::{Ahead, download_ahead};
use futures::FutureExt;
use push::Scope;
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::{mpsc, oneshot, watch};
use values::Values;

/// How often a check asks an Exchange server about each folder, whatever the
/// folders' values say (see [`values`]). The checks between ask only about
/// those whose values changed.
const EVERY_FOLDER: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Pages of item changes one folder reads in a pass before the next folder
/// has its turn, so a folder that lists thousands of messages keeps the
/// Inbox waiting for no more than 2,048 of them.
const PAGES_PER_PASS: usize = 4;

/// How long after it read the folders a pass goes on with the pages of those
/// that are still being listed with Graph. Large pages take many seconds on
/// some accounts, and new mail and the changes made here wait for the next
/// pass. Folders it didn't get to go first in that one (see [`Turn`]).
const LISTING_TIME: std::time::Duration = std::time::Duration::from_secs(10);

/// The wait before a pass that only goes on with older mail. It leaves room for
/// the texts of the newest mail, which download while the worker has nothing
/// else to do. What wakes the worker ends it.
const OLDER_MAIL_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);

/// Pages of its newest messages that a pass reads of a folder whose changes it
/// is still going through: 500 messages. More that came in at once come with
/// the folder's next changes.
const NEWEST_PAGES: usize = 10;

/// Pages without a change, one after another, after which a round of changes
/// goes on only with the next check. Graph sends some, and says to go on.
const MOST_EMPTY: usize = 40;

/// Messages that a pass asks the server about one by one, as no listing named
/// them.
const RECHECKED: usize = 100;

/// Pages of folder changes a pass reads at most. Exchange sends them all in
/// one.
const MAX_HIERARCHY_PAGES: usize = 64;

/// Messages larger than this, attachments included, download when they're
/// opened, as Gmail's do.
const LARGEST_AHEAD: i64 = DownloadPolicy::LARGEST_ATTACHMENT;

/// What Exchange answers for a sync state it no longer takes. The folder,
/// or the tree, is listed again.
const INVALID_SYNC_STATE: &str = "ErrorInvalidSyncStateData";
/// What it answers for a folder or item that is gone, or the account may
/// no longer open.
const FOLDER_NOT_FOUND: &str = "ErrorFolderNotFound";
const SYNC_FOLDER_NOT_FOUND: &str = "ErrorSyncFolderNotFound";
const ITEM_NOT_FOUND: &str = "ErrorItemNotFound";
/// What GetItem answers for an item asked for a property its kind lacks.
const INVALID_PROPERTY: &str = "ErrorInvalidPropertyRequest";
/// What it answers for an item whose data can't be read, which no retry
/// changes.
const UNREADABLE: [&str; 3] = [
    "ErrorItemCorrupt",
    "ErrorCorruptData",
    "ErrorContentConversionFailed",
];

/// `folder_checks` holds the folders left out of the account's sync that
/// were opened, which its next pass checks (#253).
pub(crate) fn spawn(
    ctx: SyncCtx,
    config: AccountConfig,
    rx: mpsc::Receiver<SyncCmd>,
    body_rx: mpsc::Receiver<PriorityFetchCmd>,
    settings_rx: watch::Receiver<crate::models::AccountSettings>,
    folder_checks: FolderChecks,
    sends: mpsc::WeakSender<()>,
) -> Vec<tokio::task::JoinHandle<()>> {
    debug_assert!(matches!(
        config.mail_protocol,
        MailProtocol::Exchange | MailProtocol::Graph
    ));
    let (signed_in_tx, signed_in_rx) = watch::channel(false);
    // One waiting signal stands for every newer one.
    let (woken_tx, woken_rx) = mpsc::channel(1);
    let pushed = push::Shared::default();
    let mut tasks = Vec::new();
    // New mail in seconds: the server's streaming notifications wake the
    // sync. Graph's mail has no such signal here.
    if config.mail_protocol == MailProtocol::Exchange {
        tasks.push(crate::net::timeouts::spawn_with(|| {
            push::run(
                ctx.clone(),
                config.clone(),
                settings_rx.clone(),
                signed_in_rx,
                woken_tx,
                Arc::clone(&pushed),
            )
        }));
    }
    let signal = Signal {
        signed_in: signed_in_tx,
        woken: woken_rx,
        pushed,
        sends,
    };
    tasks.push(crate::net::timeouts::spawn_with(|| {
        showing_checks(
            ctx.clone(),
            config.id,
            actor(
                ctx.clone(),
                config.clone(),
                rx,
                settings_rx,
                folder_checks,
                signal,
            ),
        )
    }));
    tasks.push(crate::net::timeouts::spawn_with(|| {
        body_actor(ctx, config, body_rx)
    }));
    tasks
}

/// How the sync and its push signal tell each other what happened.
struct Signal {
    /// Tells the signal, which needs a sign-in that works, that a pass
    /// reached the server (true) or that the account needs a new sign-in
    /// (false).
    signed_in: watch::Sender<bool>,
    /// Wakes the sync once the server's events named folders, which
    /// `pushed` holds.
    woken: mpsc::Receiver<()>,
    pushed: push::Shared,
    /// Wakes the submission worker, whose sends can wait for a change to their
    /// drafts.
    sends: mpsc::WeakSender<()>,
}

/// The two Exchange transports share the offline store, scheduling and
/// message ingestion. Each exclusively owns its wire format and credentials.
pub(crate) enum Mailbox {
    Ews(Arc<Client>),
    Graph(Mail),
}

impl Mailbox {
    pub(crate) async fn open(ctx: &SyncCtx, config: &AccountConfig) -> Result<Self> {
        match config.mail_protocol {
            MailProtocol::Exchange => Ok(Self::Ews(Arc::new(connect(ctx, config).await?))),
            MailProtocol::Graph => Ok(Self::Graph(graph_mail(ctx, config).await?)),
            _ => Err(CoreError::Auth("Invalid Exchange account settings".into())),
        }
    }

    /// Makes sure of a sign-in for the next request (see [`Mail::signed_in`]).
    async fn signed_in(&self) -> Result<()> {
        match self {
            Self::Graph(graph) => graph.signed_in().await,
            Self::Ews(_) => Ok(()),
        }
    }
}

/// Both the sync and submission workers must use the same mailbox and
/// signing account. A missing delegate must never fall back to /me.
pub(crate) async fn graph_mail(ctx: &SyncCtx, config: &AccountConfig) -> Result<Mail> {
    if config.mail_protocol != MailProtocol::Graph
        || config.provider != crate::models::Provider::Microsoft
        || config.auth_kind != AuthKind::Oauth2
    {
        return Err(CoreError::Auth(
            "Invalid Microsoft Graph account settings".into(),
        ));
    }
    if config.is_shared_mailbox() {
        let owner = crate::sync::engine::token_owner(&ctx.db, config).await?;
        Mail::shared(
            owner,
            config.proxy_owner(),
            &config.email,
            ctx.tokens.clone(),
        )
    } else {
        Ok(Mail::new(config.id, ctx.tokens.clone()))
    }
}

/// A client of the web services of the Exchange account `config`.
pub(crate) async fn connect(ctx: &SyncCtx, config: &AccountConfig) -> Result<Client> {
    client_for(&ctx.tokens, &ctx.credentials, config).await
}

/// A client of the web services of the Exchange account `config`, which
/// signs in as its mail does, for whatever else of the mailbox syncs too,
/// such as its calendars.
pub(crate) async fn client_for(
    tokens: &TokenProvider,
    store: &CredentialStoreHandle,
    config: &AccountConfig,
) -> Result<Client> {
    let endpoint = Endpoint {
        url: config.ews_url.clone(),
        trusted_certificate_pem: config.settings.connection.trusted_certificate_pem.clone(),
        owner: config.proxy_owner(),
    };
    if config.auth_kind == AuthKind::Oauth2 {
        let tokens = AccountTokens {
            tokens: tokens.clone(),
            account_id: config.id,
            provider: config.provider,
        };
        return Client::with_tokens(&endpoint, Arc::new(tokens));
    }
    // As the principal the account was added as, with the computer's
    // Kerberos sign-in for it.
    if config.auth_kind == AuthKind::Device {
        return Client::with_device_sign_in(&endpoint, &config.username);
    }
    let password = credentials::load_async(store.clone(), config.id, Slot::Password).await?;
    // The user name is the address unless the account has one of its own.
    let user = match config.username.trim() {
        "" => config.email.trim(),
        username => username,
    };
    Client::new(
        &endpoint,
        Credentials {
            user: user.to_owned(),
            password,
        },
    )
}

/// The access tokens of an Exchange account that signs in at its
/// organization's sign-in page, which the token provider renews.
struct AccountTokens {
    tokens: TokenProvider,
    account_id: i64,
    provider: crate::models::Provider,
}

#[async_trait::async_trait]
impl Tokens for AccountTokens {
    async fn access_token(&self, rejected: Option<&str>) -> Result<String> {
        if let Some(rejected) = rejected {
            self.tokens
                .invalidate_rejected(self.account_id, rejected)
                .await;
        }
        self.tokens
            .access_token(self.account_id, self.provider)
            .await
    }
}

/// A client of the account's web services and the ids of its well-known
/// folders, which never change, once read. Without them it isn't known
/// whether the server is there.
struct Session {
    client: Mailbox,
    folders: Option<WellKnown>,
    /// How far the changes of each folder were read, by its id.
    rounds: HashMap<i64, Round>,
    /// The changes of several folders didn't come together, so each folder is
    /// asked about on its own from then on.
    alone: bool,
    /// The first folder whose listing had to wait in the last pass.
    waited: Option<i64>,
    /// What the folders' values were, with EWS.
    values: Values,
}

/// What a pass reads of a folder that is still being listed with Graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// A page of the listing at least, so that each pass gets on.
    Sure,
    /// Nothing once the pass took its time.
    IfTime,
    /// Only the new mail, as another folder goes first. That is for the Inbox.
    NewMail,
}

/// A round of a folder's changes, from one state of it to the next. The first
/// one lists the folder.
#[derive(Default)]
struct Round {
    /// A pass ended within it.
    open: bool,
    /// The pages it had, by the ids in them.
    seen: HashSet<u64>,
    /// The pages without a change since the last one with some.
    empty: usize,
    /// When the newest message on the last page of a listing was received. The
    /// listing goes from the newest message down, so it is past all that were
    /// received later.
    passed: Option<i64>,
    /// None of the folder's messages waits for a listing or a change to name
    /// it, or the server was asked about each that does and has no work queued
    /// here.
    settled: bool,
    /// The last message that the server was asked about so far.
    asked: i64,
    /// A large page of the listing didn't come, so all are small from then on.
    small: bool,
    /// Held from a listing's first page to its last, while its passes follow
    /// each other.
    bulk_writes: Option<BulkWrites>,
}

impl Round {
    /// Whether the server goes round in a circle: it sent a page that it sent
    /// before, or many without a change. Each comes with a new link to the
    /// next, so only what is in them tells.
    fn repeats(&mut self, changes: &[ItemChange]) -> bool {
        if changes.is_empty() {
            self.empty += 1;
            if self.empty < MOST_EMPTY {
                return false;
            }
            self.empty = 0;
            return true;
        }
        self.empty = 0;
        let mut ids = changes
            .iter()
            .map(|change| match change {
                ItemChange::Created { id, .. }
                | ItemChange::Updated { id, .. }
                | ItemChange::Deleted { id }
                | ItemChange::ReadChanged { id, .. } => id,
            })
            .collect::<Vec<_>>();
        ids.sort_unstable();
        let mut hasher = DefaultHasher::new();
        ids.hash(&mut hasher);
        if self.seen.insert(hasher.finish()) {
            return false;
        }
        // The next check may go all the way round again, and past it.
        self.seen.clear();
        true
    }

    fn end(&mut self) {
        *self = Self {
            settled: self.settled,
            asked: self.asked,
            small: self.small,
            ..Self::default()
        };
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WellKnown {
    /// The root of the folders the user sees.
    root: String,
    /// The folders with a purpose, by id.
    roles: HashMap<String, &'static str>,
    /// Sync Issues, where Outlook keeps its own reports, which isn't mail.
    sync_issues: Option<String>,
}

fn role_of(name: &str) -> Option<&'static str> {
    match name {
        "inbox" => Some(roles::INBOX),
        "sentitems" => Some(roles::SENT),
        "archive" => Some(roles::ARCHIVE),
        "drafts" => Some(roles::DRAFTS),
        "deleteditems" => Some(roles::TRASH),
        "junkemail" => Some(roles::SPAM),
        _ => None,
    }
}

async fn actor(
    ctx: SyncCtx,
    mut config: AccountConfig,
    mut rx: mpsc::Receiver<SyncCmd>,
    mut settings: watch::Receiver<crate::models::AccountSettings>,
    folder_checks: FolderChecks,
    mut signal: Signal,
) {
    let mut waiters = Vec::new();
    // Waits after failures other than the server asking to wait. Those the
    // account's pace keeps.
    let mut retry = pacing::Retry::default();
    // Mail that came in before this worker started is caught up on silently.
    let live_since = ingest::live_since(now_ms());
    // The folders whose unread count was read since the worker started.
    let mut counted = HashSet::new();
    // Kept from one pass to the next. A failed pass makes the next one
    // connect again.
    let mut session: Option<Session> = None;
    let mut ahead = Ahead::default();
    // What the next pass syncs.
    let mut scope = Scope::Everything;
    // When the account's interval has the next pass of everything start,
    // which passes of what events named leave as it is.
    let mut due: Option<tokio::time::Instant> = None;
    // The next pass only goes on with older mail, which the account's state
    // doesn't show.
    let mut older = false;
    // When the last complete sync of the Inbox started.
    let mut inbox_synced = i64::MIN;
    // When the last pass that asked about every folder started, by the
    // clock, so that the time the device slept counts.
    let mut all_asked = i64::MIN;
    let unreliable = Arc::new(AtomicBool::new(false));
    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, config.id, &mut rx, &mut waiters).await {
        return;
    }
    loop {
        // Keep a wait the server asked for.
        if wait_out_pause(&ctx, config.id, &mut rx, &mut waiters).await == PauseEnd::Shutdown {
            return;
        }
        let mut quietly = std::mem::take(&mut older);
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                SyncCmd::Shutdown => return,
                SyncCmd::SyncNow {
                    complete: Some(done),
                } => waiters.push(done),
                // A connection from before may be dead.
                SyncCmd::NetworkBack => {
                    session = None;
                    scope = Scope::Everything;
                }
                SyncCmd::RunActions => {}
                _ => {
                    scope = Scope::Everything;
                    quietly = false;
                }
            }
        }
        // A check someone asked for looks at everything.
        if !waiters.is_empty() {
            scope = Scope::Everything;
            quietly = false;
        }
        let mut this = std::mem::replace(&mut scope, Scope::Everything);
        // What this pass leaves to read, which the next one reads at once.
        let mut unfinished: Option<Scope> = None;
        // A check between those of everything asks about the folders that
        // events named, and after an outage or a wait about every folder.
        if matches!(this, Scope::Check(_)) {
            this = if inbox_synced < ctx.sync_baseline.of(config.id) {
                Scope::Everything
            } else {
                this.and(push::take(&signal.pushed))
            };
        }
        // A pass of everything covers what events told so far.
        if this == Scope::Everything {
            push::forget(&signal.pushed);
        }
        // Before the settings are read, so a change that comes later needs
        // another sync for agents.
        let started = now_ms();
        // The account's settings as they are now. A folder synced again
        // goes on from where it was, so nothing more is needed for one.
        let account_id = config.id;
        let (stored, start) = match &session {
            Some(_) if !quietly => {
                begin_pass(&ctx, account_id, &mut settings, move |conn| {
                    PassStart::read(conn, account_id)
                })
                .await
            }
            // An account that isn't connected shows that until it is.
            _ => (
                current_settings(&ctx, account_id, &mut settings).await,
                None,
            ),
        };
        let before = std::mem::replace(&mut config.settings, stored);
        // What is only on the server is counted again for a new history.
        if before.mail_history != config.settings.mail_history {
            counted.clear();
        }
        let reused = session.take();
        let checks = std::mem::take(
            &mut *folder_checks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let outcome = large_step(async {
            let mut session = match reused {
                Some(session) => session,
                None => Session {
                    client: progress::watched(config.id, Mailbox::open(&ctx, &config)).await?,
                    folders: None,
                    rounds: HashMap::new(),
                    alone: false,
                    waited: None,
                    values: Values::new(Arc::clone(&unreliable)),
                },
            };
            if !quietly && start.is_none() {
                set_state(&ctx, config.id, "syncing").await;
            }
            // Changes made here reach the server before its changes are
            // read, so the pass reads what they made. Without any, new mail
            // comes first with Graph.
            let mut start = match start {
                Some(start) => Some(start),
                None => {
                    let read = move |conn: &mut rusqlite::Connection| {
                        PassStart::read(conn, account_id)
                    };
                    Some(ctx.db.read(read).await?)
                }
            };
            let is_graph = config.mail_protocol == MailProtocol::Graph;
            if start
                .as_ref()
                .is_some_and(|start| start.changes_due || (start.sends_due && !is_graph))
            {
                // They may change the folders.
                start = None;
                if make_changes(&ctx, &config, &mut session, &signal.sends).await? {
                    this = Scope::Everything;
                }
            }
            // After an outage or a wait the account is caught up only with
            // its Inbox, which the events may not have named.
            if let Scope::Pushed(changes) = &mut this
                && inbox_synced < ctx.sync_baseline.of(config.id)
            {
                let known = known_folders(&mut session);
                let known = progress::watched(config.id, known).await?;
                let inbox = known
                    .roles
                    .into_iter()
                    .find(|(_, role)| *role == roles::INBOX);
                changes.folders.extend(inbox.map(|(id, _)| id));
            }
            let read = sync_mail(
                &ctx,
                &config,
                &mut session,
                start,
                &this,
                live_since,
                &checks,
                &mut counted,
            );
            let mut pass = progress::watched(config.id, read).await?;
            if pass.inbox_complete {
                inbox_synced = started;
            }
            if pass.inbox_complete && !pass.more {
                match rest(&ctx, &config, started).await {
                    Ok(None) => {}
                    Ok(Some(at_rest)) => return Ok((session, pass, Some(at_rest))),
                    Err(error) => {
                        tracing::warn!(account_id, %error, "could not note that the account is at rest");
                    }
                }
            }
            if pass.inbox_complete {
                caught_up(&ctx, config.id, started).await;
            }
            crate::sync::engine::settle_waiting_rules(&ctx, config.id).await;
            // Those that rules queued on mail the pass brought, and those
            // made meanwhile.
            pass.misplaced = make_changes(&ctx, &config, &mut session, &signal.sends).await?;
            Ok::<_, CoreError>((session, pass, None))
        })
        .await;
        // The next check as the account's settings say, varied a little so
        // accounts don't check together; none when it checks only when asked.
        let at_rest = match &outcome {
            Ok((_, _, at_rest)) => *at_rest,
            Err(_) => None,
        };
        let interval = match at_rest {
            Some(rest) => pacing::check_interval(&config.settings, rest.app_interval),
            None => check_interval(&ctx.db, &config.settings).await,
        };
        let refused = matches!(outcome, Err(CoreError::Auth(_) | CoreError::NeedsReauth));
        // What is left to read is older than the mail that is here.
        let only_older = config.mail_protocol == MailProtocol::Graph
            && matches!(&outcome, Ok((_, pass, _)) if pass.inbox_current && !pass.misplaced);
        let (mut connected, delay) = match outcome {
            Ok((mut session, pass, _)) => {
                if !pass.more {
                    for round in session.rounds.values_mut() {
                        round.bulk_writes = None;
                    }
                }
                retry.reset();
                ctx.pace.account(config.id).reached();
                signal
                    .signed_in
                    .send_if_modified(|signed_in| !std::mem::replace(signed_in, true));
                if at_rest.is_none() {
                    set_state(&ctx, config.id, "idle").await;
                }
                ctx.bus.emit(CoreEvent::NetworkState { online: true });
                finish_waiters(&mut waiters, Ok(()));
                if this == Scope::Everything {
                    all_asked = started;
                }
                // The mailbox's calendars sync in the account's calendar
                // task, which signs in as mail just did.
                if this == Scope::Everything
                    && config.mail_protocol == MailProtocol::Exchange
                    && !config.is_shared_mailbox()
                {
                    crate::exchangecal::keep(&ctx, &config).await;
                }
                if let Mailbox::Ews(client) = &session.client {
                    let signed_in = MailSession::Exchange(client.clone());
                    ctx.calendars.mail_checked(config.id, signed_in).await;
                }
                // Folders checked that have more to read go on in the next
                // pass, which comes at once while any folder has more.
                folder_checks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(pass.unfinished_checks);
                if !matches!(this, Scope::Pushed(_)) {
                    due = interval
                        .map(|interval| tokio::time::Instant::now() + pacing::varied(interval));
                }
                let delay = if pass.misplaced {
                    unfinished = Some(Scope::Everything);
                    // A server that gives no answer may be asked for the next
                    // change in that pass, so it gets a moment.
                    Some(match session.folders {
                        Some(_) => std::time::Duration::ZERO,
                        None => pacing::SOONEST,
                    })
                } else if pass.more {
                    // The tree was read.
                    unfinished = Some(match this {
                        this @ (Scope::Everything | Scope::Check(_)) => this,
                        Scope::Pushed(mut changes) => {
                            changes.tree = false;
                            Scope::Pushed(changes)
                        }
                    });
                    Some(if only_older && !pass.at_once {
                        OLDER_MAIL_PAUSE
                    } else {
                        std::time::Duration::ZERO
                    })
                } else {
                    due.map(|due| due.saturating_duration_since(tokio::time::Instant::now()))
                };
                (Some(session), delay)
            }
            Err(error) => {
                // A failed pass checks the folders in the next.
                folder_checks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(checks);
                match error {
                    error @ (CoreError::Auth(_) | CoreError::NeedsReauth) => {
                        set_state(&ctx, config.id, "needs_reauth").await;
                        // The push signal stops until the account signs in
                        // again.
                        signal
                            .signed_in
                            .send_if_modified(|signed_in| std::mem::replace(signed_in, false));
                        finish_waiters(&mut waiters, Err(error.to_string()));
                        (None, interval.map(pacing::varied))
                    }
                    error @ CoreError::RateLimited { .. } => {
                        // The wait at the top answers the checks waiting for
                        // this one. The same pass follows it.
                        tracing::warn!(account_id = config.id, %error, "Exchange: the server asked to wait");
                        note_limit(&ctx, config.id, &error);
                        scope = this;
                        continue;
                    }
                    error => {
                        let message = error.to_string();
                        set_state_error(&ctx, config.id, "offline", &message).await;
                        ctx.bus.emit(CoreEvent::NetworkState { online: false });
                        finish_waiters(&mut waiters, Err(message));
                        // Never later than the next check would be.
                        let due = retry.failed(&error);
                        let wait = due.saturating_duration_since(tokio::time::Instant::now());
                        (
                            None,
                            Some(interval.map_or(wait, |interval| interval.min(wait))),
                        )
                    }
                }
            }
        };
        let deadline = tokio::time::sleep(delay.unwrap_or(std::time::Duration::MAX));
        tokio::pin!(deadline);
        // Bodies download in idle time, and give way as soon as anything else
        // needs the worker.
        let mut downloading =
            connected.is_some() && !at_rest.is_some_and(|rest| rest.all_downloaded);
        // The network came back, so the connection may be dead.
        let mut fresh = false;
        loop {
            let wake = next_wake(
                &mut rx,
                &mut settings,
                &mut waiters,
                deadline.as_mut(),
                &mut signal.woken,
            );
            let wake = match &connected {
                Some(session) if downloading => {
                    let download = download_ahead(&ctx, &config, &session.client, &mut ahead, wake);
                    let (wake, done) = large_step(download).await;
                    downloading = wake.is_some() && done.is_ok();
                    if let Err(error) = done {
                        tracing::warn!(account_id = config.id, %error, "Exchange body download failed; retrying after the next sync");
                        note_limit(&ctx, config.id, &error);
                    }
                    match wake {
                        Some(wake) => wake,
                        None => continue,
                    }
                }
                _ => wake.await,
            };
            // An account that checks only when asked, or whose sign-in was
            // refused, goes on waiting. Its next pass connects again.
            if matches!(wake, Wake::Returned)
                && (refused || (interval.is_none() && connected.is_some()))
            {
                fresh = true;
                continue;
            }
            // After a pass that failed, what wants the next one waits a moment.
            if connected.is_none()
                && matches!(
                    wake,
                    Wake::Sync | Wake::Returned | Wake::Pushed | Wake::Actions
                )
            {
                let at = retry.sooner(deadline.deadline());
                if at > tokio::time::Instant::now() {
                    deadline.as_mut().reset(at);
                    continue;
                }
            }
            match wake {
                Wake::Shutdown => return,
                Wake::Sync => break,
                Wake::Returned => {
                    fresh = true;
                    break;
                }
                // What the last pass left to read, or everything when the
                // account's interval is up.
                Wake::Due => {
                    older = only_older && unfinished.is_some();
                    scope = unfinished.take().unwrap_or_else(|| {
                        let since = now_ms().checked_sub(all_asked);
                        let lately = since.is_some_and(|since| {
                            (0..EVERY_FOLDER.as_millis() as i64).contains(&since)
                        });
                        if config.mail_protocol == MailProtocol::Exchange && lately {
                            Scope::Check(Changes::default())
                        } else {
                            Scope::Everything
                        }
                    });
                    break;
                }
                Wake::Pushed => {
                    let pushed = push::take(&signal.pushed);
                    // A pass of everything since covered them.
                    if pushed.is_empty() {
                        continue;
                    }
                    scope = match unfinished.take() {
                        Some(unfinished) => unfinished.and(pushed),
                        None => pushed,
                    };
                    break;
                }
                // Changes made here go out at once, without a pass, over the
                // pass's connection. A failure leaves them to the next pass,
                // which starts with them.
                Wake::Actions => match &mut connected {
                    Some(session) => {
                        let actions = make_changes(&ctx, &config, session, &signal.sends);
                        let made = large_step(actions).await;
                        match made {
                            // One got no answer. A pass asks the server for
                            // something else first, then makes those behind it.
                            Ok(false) if session.folders.is_none() => break,
                            Ok(false) => {}
                            // Mail is to be looked for in every folder.
                            Ok(true) => break,
                            Err(error) => {
                                tracing::warn!(account_id = config.id, %error, "Exchange changes failed; retrying with a sync");
                                break;
                            }
                        }
                    }
                    None => break,
                },
            }
        }
        session = connected.filter(|_| !fresh);
    }
}

/// What a pass needs from the store before it asks the server anything.
struct PassStart {
    /// Whether changes made here wait for the server, but sends.
    changes_due: bool,
    sends_due: bool,
    /// The state of the server's folder tree.
    tree: Option<String>,
    folders: Vec<SyncedFolder>,
}

impl PassStart {
    fn read(conn: &rusqlite::Connection, account_id: i64) -> Result<Self> {
        let now = now_ms();
        Ok(Self {
            changes_due: repo::actions::has_due_except_send(conn, account_id, now)?,
            sends_due: repo::actions::has_due_sends(conn, account_id, now)?,
            tree: repo::ews::folder_state(conn, account_id)?,
            folders: repo::ews::synced_folders(conn, account_id)?,
        })
    }
}

/// What a pass that left nothing to do found for the wait after it.
#[derive(Clone, Copy)]
struct AtRest {
    /// The app's interval between checks.
    app_interval: std::time::Duration,
    /// No text is left to download.
    all_downloaded: bool,
}

/// Notes in one job that the account is caught up since `started`, and at rest.
/// `None`, with nothing noted, when something here waits for the rest of the
/// pass.
async fn rest(ctx: &SyncCtx, config: &AccountConfig, started: i64) -> Result<Option<AtRest>> {
    let account_id = config.id;
    let none_to_come = ahead::none_to_come(ctx, config);
    let (pace, baseline) = (ctx.pace.clone(), ctx.sync_baseline.clone());
    let noted = ctx
        .db
        .write_telling(move |conn| {
            let now = now_ms();
            if repo::actions::has_due(conn, account_id, now)?
                || !crate::rules::overdue(conn, account_id, now - crate::rules::WAIT_LIMIT_MS)?
                    .is_empty()
            {
                return Ok((None, false));
            }
            let at_rest = AtRest {
                app_interval: stored_sync_interval(conn)?,
                all_downloaded: none_to_come(conn)?,
            };
            repo::accounts::set_caught_up(conn, account_id, started)?;
            // First, so that no agent reads the state with the sync of before.
            baseline.completed(account_id, started);
            let stored = store_end(conn, &pace, account_id, "idle", None, None)?;
            Ok((Some((at_rest, stored.changed)), stored.tells))
        })
        .await?;
    let Some((at_rest, shown)) = noted else {
        return Ok(None);
    };
    tell_caught_up(ctx, account_id, started);
    if shown {
        tell_state(ctx, account_id, "idle", None, None);
    }
    Ok(Some(at_rest))
}

enum Wake {
    Shutdown,
    /// Someone asked for a check, or the account's settings changed.
    Sync,
    /// The network came back.
    Returned,
    /// The time the last pass set for the next one came.
    Due,
    /// The server's events named folders that changed.
    Pushed,
    /// Changes were queued here.
    Actions,
}

/// Carries out the changes queued on the account's mail (see
/// [`run_actions`]), on a server that just answered something else. One that
/// is away, behind a gateway that answers in its place, would use up the tries
/// of all that waits: so once a change gets no answer, the rest waits until
/// the server gave one to another request. A change that the server fails over
/// every time still runs out of tries. Returns whether only a sync of every
/// folder shows where some of the mail is.
async fn make_changes(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    sends: &mpsc::WeakSender<()>,
) -> Result<bool> {
    // Only until a change goes out: ending one halfway would leave open
    // whether the server made it, and each request has a limit of its own.
    progress::watched(config.id, async {
        known_folders(session).await?;
        session.client.signed_in().await
    })
    .await?;
    let mut misplaced = false;
    let ran = run_actions(ctx, config, &session.client, &mut misplaced).await;
    // One wake that waits stands for every newer one.
    if let Some(sends) = sends.upgrade() {
        let _ = sends.try_send(());
    }
    match ran {
        Err(error @ CoreError::Network(_)) => {
            tracing::warn!(account_id = config.id, %error, "Exchange changes got no answer");
            session.folders = None;
        }
        outcome => outcome?,
    }
    Ok(misplaced)
}

/// Carries out the changes queued on the account's mail, all that are due,
/// but its sends, which its submission worker makes. `misplaced` is set, also
/// when this fails, if only a sync of every folder shows where some of the
/// mail is.
async fn run_actions(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    misplaced: &mut bool,
) -> Result<()> {
    loop {
        let slice = crate::queue::execute_due_on_exchange(ctx, config, client, misplaced).await?;
        if !slice.due_remaining || slice.processed == 0 {
            return Ok(());
        }
    }
}

/// Waits for the next reason to sync: a command, a settings change, the
/// time the last pass set, or the push signal.
async fn next_wake(
    rx: &mut mpsc::Receiver<SyncCmd>,
    settings: &mut watch::Receiver<crate::models::AccountSettings>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    deadline: Pin<&mut tokio::time::Sleep>,
    woken: &mut mpsc::Receiver<()>,
) -> Wake {
    tokio::select! {
        command = rx.recv() => match command {
            None | Some(SyncCmd::Shutdown) => Wake::Shutdown,
            Some(SyncCmd::SyncNow { complete: Some(done) }) => {
                waiters.push(done);
                Wake::Sync
            }
            Some(SyncCmd::RunActions) => Wake::Actions,
            Some(SyncCmd::NetworkBack) => Wake::Returned,
            Some(_) => Wake::Sync,
        },
        _ = settings.changed() => Wake::Sync,
        _ = deadline => Wake::Due,
        // Without a signal, as for Graph, its sender is gone.
        Some(()) = woken.recv() => Wake::Pushed,
    }
}

fn finish_waiters(
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    result: std::result::Result<(), String>,
) {
    for waiter in waiters.drain(..) {
        let _ = waiter.send(result.clone());
    }
}

/// What a pass found.
#[derive(Debug, Default)]
struct Pass {
    /// Some folder has more changes than the pass read.
    more: bool,
    /// In one of them that isn't only mail older than what is here.
    at_once: bool,
    /// The Inbox has all the mail the server had when the pass started, but
    /// for older mail that a listing still brings.
    inbox_current: bool,
    /// It has every change to that mail as well, such as a move or a deletion.
    /// Agents hear by this that the account is up to date, but for a folder
    /// that is still being listed.
    inbox_complete: bool,
    /// Folders left out that were checked and have more to read.
    unfinished_checks: Vec<i64>,
    /// Changes made after it left mail that only another pass, of every
    /// folder, shows where it is.
    misplaced: bool,
}

/// One pass: the folder tree, then each folder this device syncs, the Inbox
/// first, and those left out that `checks` names (#253), then the unread
/// counts of the folders that changed. If folders had to wait with their
/// listings in the last pass, the first of them follows the Inbox. A pass
/// of what the server's events named reads the tree only when they said it
/// changed, and only the folders they named of those. Of the others, a check
/// between those of every folder leaves out the ones whose values are the
/// same as when their changes were last read.
///
/// With Graph, the changes of an Inbox whose listing ended come before the
/// tree, as they bring the new mail (see [`inbox_first`]), and those of the
/// other folders in batches. A folder that has a problem of its own fails the
/// pass once the others had their turn.
#[allow(clippy::too_many_arguments)]
async fn sync_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    start: Option<PassStart>,
    scope: &Scope,
    live_since: i64,
    checks: &HashSet<i64>,
    counted: &mut HashSet<i64>,
) -> Result<Pass> {
    let cutoff = config.settings.mail_history.cutoff_ms_at(now_ms());
    // The Inbox's round, which may begin next, isn't one of an earlier pass.
    let starts = session.rounds.is_empty();
    let mut early = inbox_first(ctx, config, session, cutoff, live_since).await?;
    progress::at("reading the folders", None);
    let known = known_folders(session).await?;
    let client = &session.client;
    // The folders are as they were when the pass started, unless the tree
    // changed.
    let folders = match (client, start) {
        (Mailbox::Ews(client), Some(start)) => {
            let placed = scope.tree()
                && sync_folders(ctx, config, client, &known, start.tree.clone()).await?;
            (!placed).then_some(start.folders)
        }
        (Mailbox::Ews(client), None) => {
            if scope.tree() {
                refresh_known(ctx, config, client, &known).await?;
            }
            None
        }
        (Mailbox::Graph(client), _) => {
            graph_folders(ctx, config.id, client, &known).await?;
            None
        }
    };
    let account_id = config.id;
    let (mut folders, places) = match folders {
        Some(folders) => with_places(folders),
        None => stored_folders(ctx, account_id).await?,
    };
    let synced = |folder: &SyncedFolder| {
        repo::folders::always_synced(&folder.path, folder.role.as_deref())
            || !config.settings.unsynced_folders.contains(&folder.path)
    };
    folders.retain(|folder| {
        let checked = checks.contains(&folder.id);
        checked || (synced(folder) && scope.covers(&folder.ews_id))
    });
    // Read before the folders' changes, so what comes in between shows the
    // next time. Mail that events told of doesn't wait for it.
    let now = match client {
        Mailbox::Ews(client) if !matches!(scope, Scope::Pushed(_)) => {
            progress::at("asking which folders changed", None);
            session.values.read(client, &folders).await?
        }
        _ => HashMap::new(),
    };
    // Those with news that their values didn't tell of.
    let mut untold = Vec::new();
    let mut pass = Pass::default();
    let mut to_count = Vec::new();
    let is_inbox = |folder: &SyncedFolder| folder.role.as_deref() == Some(roles::INBOX);
    let lists = |folder: &SyncedFolder| folder.listing || folder.item_state.is_none();
    let waited = session
        .waited
        .and_then(|id| folders.iter().position(|folder| folder.id == id));
    let mut inbox_turn = Turn::Sure;
    let mut first = None;
    if let Some(at) = waited {
        if !is_inbox(&folders[at]) {
            inbox_turn = Turn::NewMail;
            first = Some(at);
        }
    } else if matches!(client, Mailbox::Graph(_))
        && starts
        && folders
            .first()
            .is_some_and(|inbox| is_inbox(inbox) && inbox.item_state.is_some())
    {
        // Nothing tells which one waited before this session began. Any of
        // them gets a page, so none stays behind if sessions are short. One
        // that is checked has a page anyway.
        let listed = (1..folders.len())
            .filter(|at| {
                let folder = &folders[*at];
                !checks.contains(&folder.id) && lists(folder)
            })
            .collect::<Vec<_>>();
        let unbegun = listed
            .iter()
            .copied()
            .filter(|at| folders[*at].item_state.is_none())
            .collect::<Vec<_>>();
        first = first_to_list(&unbegun, &listed, rand::random());
    }
    let others = usize::from(folders.first().is_some_and(is_inbox));
    let before = first.map_or(0, |at| at - others);
    folders[others..].rotate_left(before);
    // The Inbox's own turn comes between the last folder and the next one.
    let inbox_place = folders.len() - before;
    let mut inbox_waits = None;
    let mut waits = None;
    let mut sure = true;
    let listing_until = tokio::time::Instant::now() + LISTING_TIME;
    // What came for folders whose turn is still to come, and the place of the
    // first one that wasn't asked about with others.
    let mut answers = HashMap::new();
    // Those that nothing changed in.
    let mut quiet = HashSet::new();
    // With EWS those come one by one, and are kept at the end.
    let mut unchanged = Vec::new();
    let mut asked = 0;
    // The first problem with a folder, and whether it is a limit. Then only
    // what came already is read.
    let mut problem = None;
    let mut limited = false;
    for (at, folder) in folders.iter().enumerate() {
        if at == inbox_place {
            waits = waits.or(inbox_waits);
        }
        let inbox = is_inbox(folder);
        let synced = synced(folder);
        let checked = checks.contains(&folder.id);
        let same = session.values.same(folder.id, &now);
        if same
            && !checked
            && !scope.names(&folder.ews_id)
            && goes_on_from(folder, session.rounds.get(&folder.id), cutoff).is_some()
        {
            if inbox {
                (pass.inbox_current, pass.inbox_complete) = (true, true);
            }
            continue;
        }
        // Somebody looks at a folder that is checked, so it doesn't wait. The
        // sure turn is still there for the next one.
        let turn = if inbox {
            inbox_turn
        } else if checked || sure {
            Turn::Sure
        } else {
            Turn::IfTime
        };
        let before = early.take_if(|(id, _)| *id == folder.id);
        let before = before.map(|(_, read)| read).unwrap_or_default();
        let mut read = if before.current || before.more {
            before
        } else {
            if let Mailbox::Graph(graph) = client
                && at >= asked
                && !session.alone
                && !limited
            {
                let rounds = &session.rounds;
                let ready = folders.iter().enumerate().skip(at);
                let ready = ready.filter_map(|(at, folder)| {
                    let state = goes_on_from(folder, rounds.get(&folder.id), cutoff)?;
                    Some((at, folder.id, (folder.ews_id.as_str(), state)))
                });
                let batch = ready.take(BATCH_MOST).collect::<Vec<_>>();
                // One alone is asked about below.
                if batch.len() > 1 && batch[0].0 == at {
                    asked = batch.last().map_or(asked, |(at, ..)| at + 1);
                    let states = batch.iter().map(|(.., of)| *of).collect::<Vec<_>>();
                    progress::at("reading the changes of folders", None);
                    match graph.changes_together(&states).await {
                        Ok(came) => {
                            let mut states = Vec::new();
                            for ((at, id, (ews_id, _)), answer) in batch.iter().zip(came) {
                                match answer {
                                    Ok(Some(answer)) => {
                                        // Those with more to do have a turn.
                                        let folder = &folders[*at];
                                        let done = !is_inbox(folder)
                                            && counted.contains(id)
                                            && rounds.get(id).is_some_and(|round| round.settled);
                                        if done
                                            && let Some(state) = graph.without_news(&answer, ews_id)
                                        {
                                            states.push((folder.clone(), state));
                                        }
                                        answers.insert(*id, answer);
                                    }
                                    Ok(None) => {}
                                    Err(error) => {
                                        limited = true;
                                        problem = Some(error);
                                    }
                                }
                            }
                            quiet.extend(keep_states(ctx, states).await?);
                        }
                        // It may have been too much at once, or something on the
                        // way takes no batches.
                        Err(error)
                            if matches!(error, CoreError::Network(_) | CoreError::Offline)
                                || only_this_failed(&error).is_some() =>
                        {
                            tracing::warn!(account_id, %error, "asking for the changes of folders together failed; asking for each alone");
                            session.alone = true;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            let answer = answers.remove(&folder.id);
            if quiet.remove(&folder.id) {
                continue;
            }
            if limited && !answer.as_ref().is_some_and(Answer::is_whole) {
                if lists(folder) {
                    waits = waits.or(Some(folder.id));
                }
                continue;
            }
            progress::at("reading the changes of a folder", Some(folder.id));
            let round = session.rounds.entry(folder.id).or_default();
            let read = sync_items(
                ctx,
                config,
                client,
                &places,
                folder.clone(),
                round,
                answer.map_or(Start::Ask, |answer| Start::Answered(Box::new(answer))),
                cutoff,
                live_since,
                turn,
                listing_until,
            )
            .await;
            match read {
                Ok(mut read) => {
                    read.changed |= before.changed;
                    read
                }
                Err(error @ CoreError::RateLimited { .. })
                    if matches!(client, Mailbox::Graph(_)) =>
                {
                    if inbox && lists(folder) {
                        inbox_waits = Some(folder.id);
                    } else if lists(folder) {
                        waits = waits.or(Some(folder.id));
                    }
                    limited = true;
                    problem = Some(error);
                    continue;
                }
                Err(error)
                    if matches!(client, Mailbox::Graph(_))
                        && only_this_failed(&error).is_some() =>
                {
                    tracing::warn!(account_id, folder_id = folder.id, %error, "reading the changes of a folder failed");
                    problem.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            }
        };
        unchanged.extend(read.quiet.take());
        if matches!(client, Mailbox::Ews(_)) {
            if same && read.news && *scope == Scope::Everything {
                untold.push(folder.clone());
            }
            if read.current && !read.more {
                session.values.keep(folder.id, &now);
            } else {
                session.values.forget(folder.id);
            }
        }
        if read.listed && !checked && !(inbox && first.is_some()) {
            sure = false;
        }
        if read.waits {
            if inbox {
                inbox_waits = Some(folder.id);
            } else {
                waits = waits.or(Some(folder.id));
            }
        }
        if read.more {
            pass.more = true;
            pass.at_once |= !read.older;
            if !synced {
                pass.unfinished_checks.push(folder.id);
            }
        }
        if inbox {
            pass.inbox_current = read.current || read.newest;
            pass.inbox_complete = (read.current && !read.more) || read.older;
        }
        if read.current && (read.changed || !counted.contains(&folder.id)) {
            to_count.push(folder.clone());
        }
    }
    session.waited = waits.or(inbox_waits);
    if let Some(problem) = problem {
        return Err(problem);
    }
    let looked_at = unchanged
        .iter()
        .map(|(folder, _)| (folder.id, is_inbox(folder), synced(folder)))
        .collect::<Vec<_>>();
    let kept = keep_states(ctx, unchanged).await?;
    for (id, inbox, synced) in looked_at {
        if kept.contains(&id) {
            continue;
        }
        // Its listing started over meanwhile.
        session.values.forget(id);
        (pass.more, pass.at_once) = (true, true);
        if inbox {
            (pass.inbox_current, pass.inbox_complete) = (false, false);
        }
        if !synced {
            pass.unfinished_checks.push(id);
        }
    }
    if let Mailbox::Ews(client) = client {
        session.values.check(client, &untold).await?;
    }
    // The counts only explain the badges, so they never fail a sync.
    if !to_count.is_empty() {
        progress::at("counting the unread mail", None);
        match sync_counts(ctx, config, client, &to_count, counted).await {
            Ok(()) => {}
            Err(error @ CoreError::RateLimited { .. }) => return Err(error),
            Err(error) => {
                tracing::warn!(account_id, %error, "Exchange unread counts failed");
            }
        }
    }
    Ok(pass)
}

/// The one of the `listed` folders that a session's first pass begins with.
/// Half of the time it is one of the `unbegun`, which have no page of their
/// listing yet. Not always, so that one the server keeps failing on doesn't
/// hold up the rest.
fn first_to_list(unbegun: &[usize], listed: &[usize], random: u32) -> Option<usize> {
    let from = if unbegun.is_empty() || random % 2 == 1 {
        listed
    } else {
        unbegun
    };
    (!from.is_empty()).then(|| from[(random / 2) as usize % from.len()])
}

/// Keeps the states of folders that nothing changed in, all in one step, and
/// returns which are up to date now. A listing that started over meanwhile
/// goes first.
async fn keep_states(ctx: &SyncCtx, folders: Vec<(SyncedFolder, String)>) -> Result<Vec<i64>> {
    let mut kept = Vec::new();
    if folders.is_empty() {
        return Ok(kept);
    }
    let moved =
        |(folder, state): &(SyncedFolder, String)| folder.item_state.as_ref() != Some(state);
    if folders.iter().any(moved) {
        let work = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            for (folder, state) in &folders {
                if repo::ews::goes_on(&tx, folder)? {
                    repo::ews::set_item_state(&tx, folder.id, state)?;
                    kept.push(folder.id);
                }
            }
            tx.commit()?;
            Ok(kept)
        });
        work.await
    } else {
        let work = ctx.db.read(move |conn| {
            for (folder, _) in &folders {
                if repo::ews::goes_on(conn, folder)? {
                    kept.push(folder.id);
                }
            }
            Ok(kept)
        });
        work.await
    }
}

/// Where the folders are by their ids on the server, with their roles.
type Places = HashMap<String, (i64, Option<String>)>;

/// The account's folders on the server as they are stored.
async fn stored_folders(ctx: &SyncCtx, account_id: i64) -> Result<(Vec<SyncedFolder>, Places)> {
    let folders = ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id))
        .await?;
    Ok(with_places(folders))
}

fn with_places(folders: Vec<SyncedFolder>) -> (Vec<SyncedFolder>, Places) {
    let places = folders
        .iter()
        .map(|folder| (folder.ews_id.clone(), (folder.id, folder.role.clone())))
        .collect();
    (folders, places)
}

/// Whether the mail history now goes back further than the folder's listing.
fn widened(folder: &SyncedFolder, cutoff: Option<i64>) -> bool {
    match (folder.history_from, cutoff) {
        (Some(from), Some(cutoff)) => cutoff < from,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The state of a folder whose listing ended, from which its next changes go on.
/// None if it lists, or is within a `round`.
fn goes_on_from<'a>(
    folder: &'a SyncedFolder,
    round: Option<&Round>,
    cutoff: Option<i64>,
) -> Option<&'a str> {
    let open = folder.listing || round.is_some_and(|round| round.open);
    folder
        .item_state
        .as_deref()
        .filter(|_| !open && !widened(folder, cutoff))
}

/// Reads the changes of the Inbox before the folder tree, as its new mail needs
/// nothing else, and returns its id with what that did. None, or nothing read,
/// if there is more to it: the Inbox isn't stored yet, is still listed or has a
/// problem, or a message moved to a folder that isn't known. It has its turn
/// after the tree then, as with EWS.
async fn inbox_first(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<Option<(i64, FolderRead)>> {
    if !matches!(session.client, Mailbox::Graph(_)) {
        return Ok(None);
    }
    let (folders, places) = stored_folders(ctx, config.id).await?;
    let inbox = folders
        .into_iter()
        .find(|folder| folder.role.as_deref() == Some(roles::INBOX));
    let Some(inbox) = inbox else {
        return Ok(None);
    };
    let id = inbox.id;
    let round = session.rounds.entry(id).or_default();
    if goes_on_from(&inbox, Some(round), cutoff).is_none() {
        return Ok(None);
    }
    progress::at("reading the changes of a folder", Some(id));
    let read = sync_items(
        ctx,
        config,
        &session.client,
        &places,
        inbox,
        round,
        Start::BeforeTree,
        cutoff,
        live_since,
        // It doesn't list, so it has no turn to wait for.
        Turn::Sure,
        tokio::time::Instant::now(),
    );
    match read.await {
        Ok(read) => Ok(Some((id, read))),
        Err(error) if only_this_failed(&error).is_some() => Ok(None),
        Err(error) => Err(error),
    }
}

/// The ids of the account's well-known folders, which a session asks its
/// server for once.
async fn known_folders(session: &mut Session) -> Result<WellKnown> {
    if let Some(known) = &session.folders {
        return Ok(known.clone());
    }
    let known = match &session.client {
        Mailbox::Ews(client) => well_known(client).await?,
        Mailbox::Graph(client) => graph_known(client).await?,
    };
    session.folders = Some(known.clone());
    Ok(known)
}

/// Resolve roles by well-known name, even in a localized mailbox.
async fn graph_known(client: &Mail) -> Result<WellKnown> {
    let mut known = WellKnown::default();
    let names = WELL_KNOWN.into_iter().chain(["archive", SYNC_ISSUES]);
    let names = names.collect::<Vec<_>>();
    let ids = client.folder_ids(&names).await?;
    for (name, id) in names.into_iter().zip(ids) {
        let id = match id {
            Ok(id) => id,
            Err(CoreError::NotFound(_)) if !matches!(name, "msgfolderroot" | "inbox") => continue,
            Err(error) => return Err(error),
        };
        match name {
            "msgfolderroot" => known.root = id,
            SYNC_ISSUES => known.sync_issues = Some(id),
            _ => {
                if let Some(role) = role_of(name) {
                    known.roles.insert(id, role);
                }
            }
        }
    }
    Ok(known)
}

struct TreeChanges {
    changed: Vec<TreeFolder>,
    deleted: Vec<String>,
    whole: bool,
    state: Option<String>,
}

async fn graph_folders(
    ctx: &SyncCtx,
    account_id: i64,
    client: &Mail,
    known: &WellKnown,
) -> Result<()> {
    let saved = ctx
        .db
        .read(move |conn| repo::ews::folder_state(conn, account_id))
        .await?;
    let mut state = saved.clone();
    let mut whole = state.is_none();
    let mut changes = HashMap::new();
    let mut visited = HashSet::new();
    for _ in 0..MAX_HIERARCHY_PAGES {
        let page = match client.folders(state.as_deref()).await? {
            Delta::Page(page) => page,
            Delta::Expired if !whole => {
                state = None;
                whole = true;
                changes.clear();
                visited.clear();
                continue;
            }
            _ => {
                return Err(CoreError::Exchange(
                    "Microsoft Graph could not list mail folders".into(),
                ));
            }
        };
        changes.extend(page.changes);
        if !page.last && !visited.insert(page.state.clone()) {
            return Err(CoreError::Exchange(
                "Microsoft Graph repeated a folder page".into(),
            ));
        }
        state = Some(page.state);
        if page.last {
            let mut changed = Vec::new();
            let mut deleted = Vec::new();
            for (id, folder) in changes {
                match folder {
                    Some(folder) => changed.push(folder),
                    None => deleted.push(id),
                }
            }
            return place_tree(
                ctx,
                account_id,
                known,
                saved,
                TreeChanges {
                    changed,
                    deleted,
                    whole,
                    state,
                },
            )
            .await
            .map(drop);
        }
    }
    Err(CoreError::Exchange(
        "Microsoft Graph exceeded the folder page limit".into(),
    ))
}

/// The ids of the root of the folders the user sees and of the folders for
/// each purpose.
async fn well_known(client: &Client) -> Result<WellKnown> {
    let mut answers = client
        .distinguished_folders(&WELL_KNOWN)
        .await?
        .into_iter()
        .zip(WELL_KNOWN);
    let root = match answers.next() {
        Some((Ok(id), _)) => id,
        Some((Err(problem), _)) => return Err(client.error(problem)),
        None => {
            return Err(CoreError::Exchange(
                "the server named no root folder".into(),
            ));
        }
    };
    let mut known = WellKnown {
        root,
        ..WellKnown::default()
    };
    for (answer, name) in answers {
        match answer {
            Ok(id) => {
                if let Some(role) = role_of(name) {
                    known.roles.insert(id, role);
                }
            }
            // A mailbox may lack one, such as Junk Email before it's used.
            Err(problem) if problem.code() == FOLDER_NOT_FOUND => {}
            Err(problem) => return Err(client.error(problem)),
        }
    }
    // A server whose schema doesn't know Sync Issues turns the request down
    // whole, which is why it's asked for on its own. Not every server says so
    // in a SOAP fault, and this one just named the other folders, so no answer
    // is taken as a no: it would hold up each pass otherwise.
    known.sync_issues = match client.distinguished_folders(&[SYNC_ISSUES]).await {
        Ok(answers) => answers.into_iter().next().and_then(|answer| answer.ok()),
        Err(CoreError::Exchange(_) | CoreError::Network(_)) => None,
        Err(error) => return Err(error),
    };
    Ok(known)
}

/// Brings the account's folders up to date with its server's tree, as a
/// sync pass starts by doing, for work that needs the folders made
/// elsewhere since, such as an upload.
pub(crate) async fn refresh_folders(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
) -> Result<()> {
    let known = well_known(client).await?;
    refresh_known(ctx, config, client, &known).await
}

async fn refresh_known(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
    known: &WellKnown,
) -> Result<()> {
    let account_id = config.id;
    let saved = ctx
        .db
        .read(move |conn| repo::ews::folder_state(conn, account_id))
        .await?;
    sync_folders(ctx, config, client, known, saved).await?;
    Ok(())
}

/// Brings the account's folders up to date with its server's tree over a
/// connection that is open already.
pub(crate) async fn refresh_tree(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
) -> Result<()> {
    match client {
        Mailbox::Ews(client) => refresh_folders(ctx, config, client).await,
        Mailbox::Graph(client) => {
            let known = graph_known(client).await?;
            graph_folders(ctx, config.id, client, &known).await
        }
    }
}

/// Reads the folder tree's changes since `saved`, or the whole tree the first
/// time, and makes the account's folders those it places. Returns whether it
/// changed.
async fn sync_folders(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
    known: &WellKnown,
    saved: Option<String>,
) -> Result<bool> {
    let account_id = config.id;
    let mut state = saved.clone();
    let mut whole = state.is_none();
    // The last change of each folder, which is there if it holds mail.
    let mut latest: HashMap<String, bool> = HashMap::new();
    let mut gone: HashSet<String> = HashSet::new();
    let mut pages = 0;
    loop {
        let page = match client.folder_changes(state.as_deref()).await? {
            Ok(page) => page,
            // A state the server no longer takes: the tree is listed again.
            Err(problem) if problem.code() == INVALID_SYNC_STATE && !whole => {
                state = None;
                whole = true;
                latest.clear();
                gone.clear();
                continue;
            }
            Err(problem) => return Err(client.error(problem)),
        };
        for change in page.changes {
            match change {
                crate::exchange::mail::FolderChange::Changed { id, mail } => {
                    gone.remove(&id);
                    latest.insert(id, mail);
                }
                crate::exchange::mail::FolderChange::Deleted { id } => {
                    latest.remove(&id);
                    gone.insert(id);
                }
            }
        }
        state = Some(page.state);
        pages += 1;
        if page.last {
            break;
        }
        if pages == MAX_HIERARCHY_PAGES {
            return Err(CoreError::Exchange(
                "the server kept sending folder changes".into(),
            ));
        }
    }
    // Calendars, contacts and the like aren't kept.
    let mut deleted = gone.into_iter().collect::<Vec<_>>();
    let mut mail = Vec::new();
    for (id, holds_mail) in latest {
        if holds_mail {
            mail.push(id);
        } else {
            deleted.push(id);
        }
    }
    let mut changed = Vec::new();
    for batch in mail.chunks(BATCH) {
        for (id, answer) in batch.iter().zip(client.folders(batch).await?) {
            match answer {
                Ok(info) => changed.push(TreeFolder {
                    ews_id: info.id,
                    parent_id: info.parent_id,
                    name: info.name,
                    mail: info.mail,
                    hidden: info.hidden,
                }),
                // Gone since it changed.
                Err(problem) if problem.code() == FOLDER_NOT_FOUND => deleted.push(id.clone()),
                Err(problem) => return Err(client.error(problem)),
            }
        }
    }
    place_tree(
        ctx,
        account_id,
        known,
        saved,
        TreeChanges {
            changed,
            deleted,
            whole,
            state,
        },
    )
    .await
}

async fn place_tree(
    ctx: &SyncCtx,
    account_id: i64,
    known: &WellKnown,
    saved: Option<String>,
    changes: TreeChanges,
) -> Result<bool> {
    let TreeChanges {
        changed,
        deleted,
        whole,
        state,
    } = changes;
    if !whole && changed.is_empty() && deleted.is_empty() {
        if state != saved {
            ctx.db
                .write(move |conn| repo::ews::set_folder_state(conn, account_id, state.as_deref()))
                .await?;
        }
        return Ok(false);
    }
    let known = known.clone();
    let (removed, moved) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::ews::change_tree(&tx, account_id, &changed, &deleted, whole)?;
            let tree = repo::ews::tree(&tx, account_id)?;
            let placed = placed_folders(&tree, &known);
            // Never replace a mailbox with an incomplete or wrongly rooted
            // hierarchy. Roll back the tree and its cursor together.
            if known.roles.values().any(|role| *role == roles::INBOX)
                && !placed
                    .iter()
                    .any(|folder| folder.role == Some(roles::INBOX))
            {
                return Err(CoreError::Exchange(
                    "Mailbox listing is missing the Inbox".into(),
                ));
            }
            let outcome = repo::ews::place_folders(&tx, account_id, &placed)?;
            repo::ews::set_folder_state(&tx, account_id, state.as_deref())?;
            tx.commit()?;
            Ok(outcome)
        })
        .await?;
    let mut thread_ids = removed.thread_ids;
    for thread_id in moved {
        if !thread_ids.contains(&thread_id) {
            thread_ids.push(thread_id);
        }
    }
    publish(ctx, thread_ids, removed.paths).await;
    Ok(true)
}

/// The folders of the tree the account syncs, parents first: the folders
/// that hold mail under the root of those the user sees, but those hidden,
/// Sync Issues, and the folders in them. Each one's path is the names of the
/// folders it's in and its own.
fn placed_folders(tree: &[TreeFolder], known: &WellKnown) -> Vec<PlacedFolder> {
    let mut children: HashMap<&str, Vec<&TreeFolder>> = HashMap::new();
    for folder in tree {
        if let Some(parent) = folder.parent_id.as_deref() {
            children.entry(parent).or_default().push(folder);
        }
    }
    for folders in children.values_mut() {
        folders.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.ews_id.cmp(&b.ews_id)));
    }
    let mut placed = Vec::new();
    // EWS names no folder for Outlook's Archive button, so a folder at the
    // top called Archive is it, as an IMAP folder with that name and no
    // special use is.
    let mut archive_found = known.roles.values().any(|role| *role == roles::ARCHIVE);
    // A tree has no cycles, but what the server sends is checked anyway.
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(known.root.as_str(), None::<String>)]);
    while let Some((parent, prefix)) = queue.pop_front() {
        for folder in children.get(parent).into_iter().flatten() {
            if !folder.mail
                || folder.hidden
                || known.sync_issues.as_deref() == Some(folder.ews_id.as_str())
                || !seen.insert(folder.ews_id.as_str())
            {
                continue;
            }
            let path = match &prefix {
                Some(prefix) => format!("{prefix}{}{}", repo::ews::DELIMITER, folder.name),
                None => folder.name.clone(),
            };
            let mut role = known.roles.get(&folder.ews_id).copied();
            if role.is_none()
                && !archive_found
                && parent == known.root
                && roles::names_archive(&folder.name)
            {
                archive_found = true;
                role = Some(roles::ARCHIVE);
            }
            placed.push(PlacedFolder {
                ews_id: folder.ews_id.clone(),
                path: path.clone(),
                role,
                parent_id: (parent != known.root).then(|| parent.to_owned()),
            });
            queue.push_back((folder.ews_id.as_str(), Some(path)));
        }
    }
    placed
}

/// What reading a folder's changes did.
#[derive(Debug, Default)]
struct FolderRead {
    /// It has more changes than the pass read.
    more: bool,
    /// What it still lacks is the rest of its listing, and all newer mail is
    /// here.
    older: bool,
    /// It's up to date.
    current: bool,
    /// All the mail that came in since the last one is here. Older mail may
    /// still come.
    newest: bool,
    /// Its mail changed on the server, or here, so its unread count may
    /// have. Changes to mail before the account's history count too.
    changed: bool,
    /// Mail here changed by it.
    news: bool,
    /// It took a turn at its listing.
    listed: bool,
    /// Its listing waits for another pass, without a turn in this one.
    waits: bool,
    /// Nothing changed in it: the folder and its state on the server now, which
    /// the pass keeps with those of the others.
    quiet: Option<(SyncedFolder, String)>,
}

/// How the changes of a folder begin.
enum Start {
    /// With a question to the server.
    Ask,
    /// With what the server answered already.
    Answered(Box<Answer>),
    /// With a question, before this pass read the folder tree. The folder is
    /// neither current nor has it more to read if that needs the tree, and what
    /// was read so far is kept.
    BeforeTree,
}

/// Reads the changes of `folder` since its state, or lists all of it,
/// downloading the mail received within the account's mail history. A
/// listing that downloaded less than the history now asks for starts again,
/// as does one whose state the server no longer takes, and one that runs
/// while the history is shorter keeps that its later pages skip more.
/// `places` has the account's folders by their ids on the server, and `round`
/// is where the last pass ended. With Graph, `turn` tells what a listing may
/// read, and it ends its turn with the page that is there after `listing_until`.
#[allow(clippy::too_many_arguments)]
async fn sync_items(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    places: &Places,
    mut folder: SyncedFolder,
    round: &mut Round,
    start: Start,
    cutoff: Option<i64>,
    live_since: i64,
    turn: Turn,
    listing_until: tokio::time::Instant,
) -> Result<FolderRead> {
    let mut read = FolderRead::default();
    let before_tree = matches!(start, Start::BeforeTree);
    let mut answer = match start {
        Start::Answered(answer) => Some(answer),
        _ => None,
    };
    if widened(&folder, cutoff) || (folder.item_state.is_none() && !folder.listing) {
        begin_listing(ctx, &mut folder, cutoff).await?;
    } else if folder.listing && folder.history_from != cutoff {
        // A shorter history: the mail before it that the rest of the
        // listing skips comes when a longer one lists the folder again.
        let folder_id = folder.id;
        ctx.db
            .write(move |conn| repo::ews::narrow_listing(conn, folder_id, cutoff))
            .await?;
        folder.history_from = cutoff;
    }
    let in_turns = matches!(client, Mailbox::Graph(_));
    if in_turns
        && folder.listing
        && turn == Turn::IfTime
        && tokio::time::Instant::now() >= listing_until
    {
        (read.more, read.older, read.waits) = (true, true, true);
        return Ok(read);
    }
    read.listed = folder.listing;
    // The rest of a round is about older mail.
    let goes_on = folder.item_state.is_some() && (folder.listing || round.open);
    // The round lists the folder from its newest message on.
    let mut lists = folder.item_state.is_none();
    if goes_on || lists {
        (round.settled, round.asked) = (false, 0);
    }
    if lists {
        round.end();
    }
    if goes_on && let Mailbox::Graph(graph) = client {
        read.newest = read_newest(
            ctx,
            config,
            client,
            graph,
            places,
            &folder,
            round.passed,
            cutoff,
            live_since,
        )
        .await?;
    }
    // Some of the newest mail here may be new. It shows once a page tells how
    // far the listing got, so that one is small.
    let mut placeless = goes_on && folder.listing && round.passed.is_none() && !read.newest;
    if in_turns && turn == Turn::NewMail && goes_on && folder.listing && !placeless {
        round.open = true;
        (read.more, read.older, read.waits) = (true, read.newest, true);
        return Ok(read);
    }
    let mut relisted = false;
    let mut visited = HashSet::new();
    for _ in 0..PAGES_PER_PASS {
        let next = match client {
            Mailbox::Graph(graph) => {
                let state = folder.item_state.as_deref();
                let large = folder.listing && !round.small && !placeless;
                let came = match state {
                    Some(state) => answer.take().map(|answer| (*answer, state)),
                    None => None,
                };
                if let Some((answer, state)) = came {
                    graph.messages_in(answer, &folder.ews_id, state).await?
                } else {
                    match graph.messages(&folder.ews_id, state, large).await {
                        // Too much at once for the app, the server or a slow
                        // connection.
                        Err(
                            CoreError::ResponseTooLarge { .. }
                            | CoreError::Network(_)
                            | CoreError::Offline,
                        ) if large => {
                            round.small = true;
                            graph.messages(&folder.ews_id, state, false).await?
                        }
                        page => page?,
                    }
                }
            }
            Mailbox::Ews(ews) => match ews
                .item_changes(&folder.ews_id, folder.item_state.as_deref())
                .await?
            {
                Ok(page) => Delta::Page(MessagePage {
                    page,
                    items: HashMap::new(),
                    left_out: Vec::new(),
                }),
                Err(problem) if problem.code() == INVALID_SYNC_STATE => Delta::Expired,
                Err(problem)
                    if matches!(problem.code(), SYNC_FOLDER_NOT_FOUND | FOLDER_NOT_FOUND) =>
                {
                    Delta::Missing
                }
                Err(problem) => return Err(ews.error(problem)),
            },
        };
        let mut page = match next {
            Delta::Page(page) => page,
            Delta::Expired | Delta::Missing if before_tree => {
                return Ok(FolderRead {
                    changed: read.changed,
                    ..FolderRead::default()
                });
            }
            Delta::Expired if !relisted => {
                relisted = true;
                visited.clear();
                lists = true;
                placeless = false;
                round.end();
                (round.settled, round.asked) = (false, 0);
                begin_listing(ctx, &mut folder, cutoff).await?;
                continue;
            }
            Delta::Expired => {
                return Err(CoreError::Exchange(
                    "The new mailbox sync state expired".into(),
                ));
            }
            // Gone since the tree was read, which the next pass finds.
            Delta::Missing => return Ok(read),
        };
        if matches!(client, Mailbox::Ews(_))
            && page.page.changes.is_empty()
            && page.page.last
            && !folder.listing
        {
            progress::moved();
            read.current = true;
            read.quiet = Some((folder, page.page.state));
            return Ok(read);
        }
        if let Mailbox::Graph(graph) = client {
            if !page.page.last && !visited.insert(page.page.state.clone()) {
                return Err(CoreError::Exchange(
                    "Microsoft Graph repeated a message page".into(),
                ));
            }
            resolve_graph_moves(ctx, config.id, graph, folder.id, &mut page).await?;
            // Mail in a folder that isn't known goes, unless the tree has it.
            let mut parents = page.items.values().filter_map(|it| it.folder_id.as_ref());
            if before_tree && parents.any(|parent| !places.contains_key(parent)) {
                return Ok(FolderRead {
                    changed: read.changed,
                    ..FolderRead::default()
                });
            }
        }
        if folder.listing && !page.page.last {
            round
                .bulk_writes
                .get_or_insert_with(|| ctx.db.bulk_writes());
        }
        let applied = apply_page(
            ctx,
            config,
            client,
            places,
            &folder,
            &mut page,
            Feed::Changes,
            cutoff,
            live_since,
        );
        let Some(news) = applied.await? else {
            read.more = true;
            return Ok(read);
        };
        read.news |= news;
        progress::moved();
        if !page.left_out.is_empty() {
            (round.settled, round.asked) = (false, 0);
        }
        let page = page.page;
        if page.last {
            round.bulk_writes = None;
        }
        read.changed |= !page.changes.is_empty();
        if folder.listing {
            let received = page.changes.iter().filter_map(|change| match change {
                ItemChange::Created { received_ms, .. }
                | ItemChange::Updated { received_ms, .. } => *received_ms,
                _ => None,
            });
            round.passed = received.max().or(round.passed);
        }
        folder.item_state = Some(page.state);
        if let Mailbox::Graph(graph) = client {
            read.newest |= lists && !page.changes.is_empty();
            if page.last {
                if folder.listing {
                    let ended = folder.clone();
                    let goes_on = ctx
                        .db
                        .write(move |conn| {
                            let tx = conn.transaction()?;
                            let goes_on = repo::ews::goes_on(&tx, &ended)?;
                            if goes_on {
                                repo::ews::end_listing(&tx, ended.id)?;
                                tx.commit()?;
                            }
                            Ok(goes_on)
                        })
                        .await?;
                    if !goes_on {
                        read.more = true;
                        return Ok(read);
                    }
                    folder.listing = false;
                }
                round.end();
                read.current = true;
                if !round.settled && before_tree {
                    // Those can be in a folder that isn't known.
                    let folder_id = folder.id;
                    let waiting = ctx
                        .db
                        .read(move |conn| repo::ews::unlisted(conn, folder_id, 0, None, 1))
                        .await?;
                    round.settled = waiting.is_empty();
                    read.current = round.settled;
                } else if !round.settled {
                    settle(
                        ctx,
                        config,
                        client,
                        graph,
                        places,
                        &folder,
                        round,
                        &mut read,
                        !goes_on && !lists,
                        cutoff,
                        live_since,
                    )
                    .await?;
                }
                // Mail that came in meanwhile is only in the next changes.
                read.more |= goes_on && !read.newest;
                return Ok(read);
            }
            if round.repeats(&page.changes) {
                tracing::warn!(
                    account_id = config.id,
                    folder_id = folder.id,
                    listing = folder.listing,
                    "Microsoft Graph sends the same pages again; going on with the next check"
                );
                round.open = true;
                read.older = folder.listing && read.newest;
                return Ok(read);
            }
            if placeless && round.passed.is_some() {
                placeless = false;
                read.newest = read_newest(
                    ctx,
                    config,
                    client,
                    graph,
                    places,
                    &folder,
                    round.passed,
                    cutoff,
                    live_since,
                )
                .await?;
            }
        }
        if page.last {
            if folder.listing {
                let Some(removed) = finish_listing(ctx, folder).await? else {
                    read.more = true;
                    return Ok(read);
                };
                read.changed |= !removed.thread_ids.is_empty();
                publish(ctx, removed.thread_ids, removed.paths).await;
            }
            read.current = true;
            return Ok(read);
        }
        if in_turns
            && folder.listing
            && (tokio::time::Instant::now() >= listing_until || turn == Turn::NewMail && !lists)
        {
            break;
        }
    }
    round.open = true;
    read.more = true;
    read.waits = in_turns && folder.listing && turn == Turn::NewMail;
    read.older = folder.listing && read.newest;
    Ok(read)
}

/// Reads the newest messages of `folder` while its changes are still being
/// gone through, which start with the mail of when that began. It reads until
/// a page ends with a message that a listing or a change named. Returns whether
/// all of the new mail is here.
///
/// A message that isn't here is new if it was received since the worker
/// started, or if the listing is past its place: received after `passed`, it
/// wasn't there yet. The place among the messages here doesn't tell, as one of
/// them can have moved in from another folder. (One that was moved here from
/// this device, or that this folder got through the changes of another one,
/// counts as named, so on the last place of a full page it can end the reading
/// early. The next pass or the listing's end makes up for it.) A worker that
/// starts within a listing first knows its place after a page of it, so a pass
/// without one reads the newest messages again then. The rest is left to the
/// listing.
///
/// Of more than [`NEWEST_PAGES`] of new mail, what is older comes only with the
/// folder's changes after the listing, and the account isn't up to date before.
#[allow(clippy::too_many_arguments)]
async fn read_newest(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    graph: &Mail,
    places: &Places,
    folder: &SyncedFolder,
    passed: Option<i64>,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<bool> {
    let account_id = config.id;
    let old = |item: &Item| {
        cutoff
            .zip(item.received_ms)
            .is_some_and(|(cutoff, received)| received < cutoff)
    };
    let mut items = Vec::new();
    let mut known = HashSet::new();
    let mut reached = false;
    let mut next = None;
    for _ in 0..NEWEST_PAGES {
        let page = match graph.newest(&folder.ews_id, next.as_deref()).await {
            Ok(Some(page)) => page,
            Ok(None) => return Ok(false),
            Err(error) => {
                let Some(problem) = only_this_failed(&error) else {
                    return Err(error);
                };
                tracing::warn!(
                    account_id,
                    folder_id = folder.id,
                    problem,
                    "reading the newest mail failed; the older mail goes on"
                );
                break;
            }
        };
        let ids = page
            .items
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let folder_id = folder.id;
        let (here, named) = ctx
            .db
            .read(move |conn| {
                Ok((
                    repo::ews::known_ids(conn, account_id, &ids)?,
                    repo::ews::met_ids(conn, folder_id, &ids)?,
                ))
            })
            .await?;
        known.extend(here);
        reached = page.next.is_none()
            || page
                .items
                .last()
                .is_some_and(|last| named.contains(&last.id) || old(last));
        items.extend(page.items);
        if reached {
            break;
        }
        next = page.next;
    }
    let since = items.last().and_then(|item: &Item| item.received_ms);
    let mut left = false;
    items.retain(|item| {
        let new = !folder.listing
            || item.received_ms.is_some_and(|received| {
                received >= live_since || passed.is_some_and(|passed| received > passed)
            });
        let keep = new || known.contains(&item.id);
        left |= !keep && passed.is_none() && !old(item);
        keep
    });
    let mut changes = items
        .iter()
        .map(|item| ItemChange::Updated {
            id: item.id.clone(),
            kind: ItemKind::Message,
            received_ms: item.received_ms,
        })
        .collect::<Vec<_>>();
    let mut items = items
        .into_iter()
        .map(|item| (item.id.clone(), item))
        .collect::<HashMap<_, _>>();
    // Mail an earlier pass found this way that isn't there anymore.
    let mut failed = None;
    if let Some(after) = since {
        let folder_id = folder.id;
        let gone = ctx
            .db
            .read(move |conn| repo::ews::unlisted(conn, folder_id, 0, Some(after), RECHECKED))
            .await?;
        let gone = gone.into_iter().map(|(_, id)| id);
        let gone = gone.filter(|id| !items.contains_key(id));
        let asked = ask_about(graph, account_id, &gone.collect::<Vec<_>>()).await;
        changes.extend(asked.changes);
        items.extend(asked.items);
        failed = asked.failed;
    }
    if !changes.is_empty() {
        let mut page = MessagePage {
            page: ItemPage {
                state: String::new(),
                last: false,
                changes,
            },
            items,
            left_out: Vec::new(),
        };
        let applied = apply_page(
            ctx,
            config,
            client,
            places,
            folder,
            &mut page,
            Feed::Newest,
            cutoff,
            live_since,
        );
        if applied.await?.is_none() {
            return match failed {
                Some(error) => Err(error),
                None => Ok(false),
            };
        }
    }
    match failed {
        Some(error) => Err(error),
        None => Ok(reached && !left),
    }
}

/// What the server said of single messages.
#[derive(Default)]
struct Asked {
    /// Those it answered for.
    ids: Vec<String>,
    /// The deletion of each that is gone, and a change to each that is there.
    changes: Vec<ItemChange>,
    items: HashMap<String, Item>,
    /// Why it didn't answer for the others.
    failed: Option<CoreError>,
}

/// Asks the server where messages are, a batch at a time, until a limit or no
/// answer ends that. One it gives no good answer for stays as it is.
async fn ask_about(graph: &Mail, account_id: i64, ids: &[String]) -> Asked {
    let mut asked = Asked::default();
    let mut problems = HashMap::<_, usize>::new();
    for batch in ids.chunks(BATCH_MOST) {
        let answers = match graph.items(batch).await {
            Ok(answers) => answers,
            Err(error) => match only_this_failed(&error) {
                Some(problem) => {
                    *problems.entry(problem).or_default() += batch.len();
                    continue;
                }
                None => {
                    asked.failed = Some(error);
                    break;
                }
            },
        };
        for (id, answer) in batch.iter().zip(answers) {
            match answer {
                Ok(Some(item)) => {
                    asked.changes.push(ItemChange::Updated {
                        id: id.clone(),
                        kind: ItemKind::Message,
                        received_ms: item.received_ms,
                    });
                    asked.items.insert(id.clone(), item);
                }
                Ok(None) => asked.changes.push(ItemChange::Deleted { id: id.clone() }),
                Err(error) => {
                    match only_this_failed(&error) {
                        Some(problem) => *problems.entry(problem).or_default() += 1,
                        None => {
                            asked.failed.get_or_insert(error);
                        }
                    }
                    continue;
                }
            }
            asked.ids.push(id.clone());
        }
        if asked.failed.is_some() {
            break;
        }
    }
    for (problem, messages) in problems {
        tracing::warn!(
            account_id,
            problem,
            messages,
            "Microsoft Graph didn't say where messages are; they stay"
        );
    }
    asked
}

/// Asks the server about the messages of `folder` that no listing and no change
/// named, once a `whole` round of changes after the listing could have: mail
/// that came in and went again while the listing ran, or that was gone when the
/// folder was listed again. Or what the server gave no good answer for then.
/// Tells `read` whether to go on at once.
///
/// Each pass asks about those after the last ones, so some without a good
/// answer don't hold up the rest. A pass that learned nothing leaves the next
/// ones to the next check. The question about those without an answer comes
/// again after the folder's next listing, after changes that took more than one
/// pass or were short of a message, or once the account connects anew.
#[allow(clippy::too_many_arguments)]
async fn settle(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    graph: &Mail,
    places: &Places,
    folder: &SyncedFolder,
    round: &mut Round,
    read: &mut FolderRead,
    whole: bool,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<()> {
    let (folder_id, past) = (folder.id, round.asked);
    let waiting = ctx
        .db
        .read(move |conn| repo::ews::unlisted(conn, folder_id, past, None, RECHECKED))
        .await?;
    let Some(&(last, _)) = waiting.last() else {
        round.settled = true;
        return Ok(());
    };
    if !whole {
        read.more = true;
        return Ok(());
    }
    let all = waiting.len() < RECHECKED;
    let ids = waiting.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
    let Asked {
        ids,
        changes,
        items,
        failed,
    } = ask_about(graph, config.id, &ids).await;
    let mut page = MessagePage {
        page: ItemPage {
            state: String::new(),
            last: true,
            changes,
        },
        items,
        left_out: Vec::new(),
    };
    let applied = apply_page(
        ctx,
        config,
        client,
        places,
        folder,
        &mut page,
        Feed::Recheck,
        cutoff,
        live_since,
    );
    if applied.await?.is_none() {
        read.more = true;
        return match failed {
            Some(error) => Err(error),
            None => Ok(()),
        };
    }
    // One answer is enough, whatever became of each.
    let (account_id, learned) = (config.id, !ids.is_empty());
    let asked = folder.clone();
    let goes_on = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // A listing that started over marked them anew.
            if !repo::ews::goes_on(&tx, &asked)? {
                return Ok(false);
            }
            for id in ids {
                if let Some(kept) = repo::ews::message(&tx, account_id, &id)? {
                    repo::ews::set_unlisted(&tx, kept.id, false)?;
                }
            }
            tx.commit()?;
            Ok(true)
        })
        .await?;
    if let Some(error) = failed {
        return Err(error);
    }
    if !goes_on {
        read.more = true;
        return Ok(());
    }
    (round.asked, round.settled) = (last, all);
    read.changed |= learned;
    read.more = learned && !all;
    Ok(())
}

/// A removal in the source delta can arrive before the destination delta.
/// Check only messages still filed here. Their mailbox-wide immutable IDs
/// preserve local labels, cached MIME and pending work across a move.
async fn resolve_graph_moves(
    ctx: &SyncCtx,
    account_id: i64,
    graph: &Mail,
    folder_id: i64,
    data: &mut MessagePage,
) -> Result<()> {
    let removed: Vec<_> = data
        .page
        .changes
        .iter()
        .filter_map(|change| match change {
            ItemChange::Deleted { id } => Some(id.clone()),
            _ => None,
        })
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    let here = ctx
        .db
        .read(move |conn| {
            let mut here = Vec::new();
            for id in removed {
                if let Some(kept) = repo::ews::message(conn, account_id, &id)?
                    && repo::ews::server_folder(conn, &kept)? == Some(folder_id)
                {
                    here.push(id);
                }
            }
            Ok(here)
        })
        .await?;
    let mut read = graph.read_each(here).await?;
    // Whether these are gone isn't known.
    data.page.changes.retain(
        |change| !matches!(change, ItemChange::Deleted { id } if read.left_out.contains(id)),
    );
    data.left_out.append(&mut read.left_out);
    for change in &mut data.page.changes {
        let ItemChange::Deleted { id } = change else {
            continue;
        };
        let Some(item) = read.items.remove(id) else {
            continue;
        };
        let received_ms = item.received_ms;
        data.items.insert(id.clone(), item);
        *change = ItemChange::Updated {
            id: id.clone(),
            kind: ItemKind::Message,
            received_ms,
        };
    }
    Ok(())
}

async fn begin_listing(
    ctx: &SyncCtx,
    folder: &mut SyncedFolder,
    cutoff: Option<i64>,
) -> Result<()> {
    let folder_id = folder.id;
    ctx.db
        .write(move |conn| repo::ews::begin_listing(conn, folder_id, cutoff))
        .await?;
    folder.item_state = None;
    folder.listing = true;
    folder.history_from = cutoff;
    Ok(())
}

/// Ends the listing of `folder`, whose last page is stored. None if it started
/// over since.
async fn finish_listing(ctx: &SyncCtx, folder: SyncedFolder) -> Result<Option<Removed>> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            if !repo::ews::goes_on(&tx, &folder)? {
                return Ok(None);
            }
            let removed = repo::ews::finish_listing(&tx, folder.id)?;
            tx.commit()?;
            Ok(Some(removed))
        })
        .await
}

/// Where the messages of a page come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feed {
    /// The folder's listing, or its changes since.
    Changes,
    /// The newest messages, read while older changes still come.
    Newest,
    /// What the server said of single messages.
    Recheck,
}

/// Applies a page of changes to `folder`'s mail and keeps the page's state
/// with them, if it has one. Returns whether mail here changed. None, with
/// nothing kept, if the folder's listing started over since `folder` was read:
/// another worker does that while a sync runs.
#[allow(clippy::too_many_arguments)]
async fn apply_page(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    places: &Places,
    folder: &SyncedFolder,
    data: &mut MessagePage,
    feed: Feed,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<Option<bool>> {
    let account_id = config.id;
    let page = &data.page;
    let ids = page
        .changes
        .iter()
        .filter_map(|change| match change {
            ItemChange::Created { id, .. } | ItemChange::Updated { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let known = ctx
        .db
        .read(move |conn| repo::ews::known_ids(conn, account_id, &ids))
        .await?;
    // The properties of the items changed here, and of those new here, but
    // mail received before the account's mail history that isn't here: what
    // a listing finds, or a change to it. Mail new to the folder comes
    // whenever it was received, as a message moved in keeps its date.
    let mut wanted = Vec::new();
    for change in &page.changes {
        let (ItemChange::Created {
            id,
            kind,
            received_ms,
        }
        | ItemChange::Updated {
            id,
            kind,
            received_ms,
        }) = change
        else {
            continue;
        };
        if *kind == ItemKind::Other {
            continue;
        }
        let old = cutoff
            .zip(*received_ms)
            .is_some_and(|(cutoff, received)| received < cutoff);
        // Mail a listing finds, or a change to mail the folder had, rather
        // than mail new to it.
        let had = folder.listing || matches!(change, ItemChange::Updated { .. });
        if old && had && !known.contains(id) {
            continue;
        }
        if !wanted.iter().any(|(wanted, _)| wanted == id) {
            wanted.push((id.clone(), *kind));
        }
    }
    let items = match client {
        Mailbox::Ews(ews) => read_items(ews, &wanted).await?,
        Mailbox::Graph(_) => wanted
            .into_iter()
            .filter_map(|(id, _)| data.items.remove(&id).map(|item| (id, item)))
            .collect(),
    };
    let changes = page.changes.clone();
    let left_out = data.left_out.clone();
    let state = page.state.clone();
    let folder = folder.clone();
    let places = places.clone();
    let live = !folder.listing || feed == Feed::Newest;
    let proves = places
        .get(&folder.ews_id)
        .is_some_and(|(_, role)| matches!(role.as_deref(), Some(roles::SENT | roles::INBOX)));
    if folder.listing && feed == Feed::Changes {
        ctx.db.bulk_turn().await;
    }
    let applied = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            if !repo::ews::goes_on(&tx, &folder)? {
                return Ok(None);
            }
            let mut importer = Importer::new(&tx, account_id)?;
            // Rules sort mail that arrives (#238), as changes report it; a
            // listing finds history.
            let sorter = live
                .then(|| crate::rules::Sorter::load(&tx, account_id))
                .transpose()?;
            let mut touched = Vec::new();
            let mut removed = Removed::default();
            // New mail whose rules wait for its body, which comes once the
            // page is stored.
            let mut waiting = Vec::new();
            for change in changes {
                match change {
                    ItemChange::Created { id, .. } | ItemChange::Updated { id, .. } => {
                        let Some(item) = items.get(&id) else {
                            continue;
                        };
                        // A message on its way out, as one sent from here,
                        // is kept once the server filed it in Sent Items.
                        if item.submitted() {
                            if let Some(kept) = repo::ews::message(&tx, account_id, &id)? {
                                removed.extend(repo::ews::forget(&tx, kept.id)?);
                            }
                            continue;
                        }
                        // Where the server has it now: here, or a folder
                        // it moved to keeping its id, as Deleted Items can.
                        let parent = item.folder_id.as_deref().unwrap_or(&folder.ews_id);
                        let place = places.get(parent);
                        if let Some(kept) = repo::ews::message(&tx, account_id, &id)? {
                            // Graph keeps a draft's immutable ID when it sends.
                            // The Drafts feed can still replay an earlier version
                            // after Sent Items (or the send worker) filed it.
                            if item.graph_draft_key.is_some() && !kept.is_draft {
                                continue;
                            }
                            let Some((target, _)) = place else {
                                // In a folder this device doesn't keep.
                                removed.extend(repo::ews::forget(&tx, kept.id)?);
                                continue;
                            };
                            // A message changed on the server, as a draft
                            // edited on another device, comes again whole,
                            // unless work queued on it waits.
                            let changed = content_changed(&kept, item);
                            if !changed || repo::actions::has_pending_for_message(&tx, kept.id)? {
                                // One that moved in is for this folder's
                                // changes to name too.
                                let waits = feed == Feed::Newest
                                    && (kept.folder_id != Some(*target)
                                        || repo::ews::is_unlisted(&tx, kept.id)?);
                                let kept_changed = repo::ews::keep_message(
                                    &tx,
                                    &kept,
                                    *target,
                                    item.is_read,
                                    item.flagged(),
                                )?;
                                if waits {
                                    repo::ews::set_unlisted(&tx, kept.id, true)?;
                                }
                                // One that an earlier version of the app kept.
                                if !changed
                                    && kept.is_draft
                                    && kept.graph_draft_key.is_none()
                                    && let Some(version) = &item.graph_draft_key
                                {
                                    repo::ews::set_draft_version(&tx, kept.id, version)?;
                                }
                                // Another device sent or declined the read
                                // receipt.
                                let answered = item.receipt_answered()
                                    && repo::messages::mark_receipt_handled(&tx, kept.id)?;
                                if kept_changed || answered {
                                    touched.extend(kept.thread_id);
                                }
                                continue;
                            }
                            removed.extend(repo::ews::remove_message(&tx, &kept)?);
                        }
                        // New mail lands in the folder that lists it, so a
                        // folder it moved to doesn't list it twice.
                        let Some((target, role)) = place.filter(|(target, _)| *target == folder.id)
                        else {
                            continue;
                        };
                        let (headers, imported) = match store_new(
                            &tx,
                            &mut importer,
                            account_id,
                            &id,
                            item,
                            Place {
                                folder_id: *target,
                                role: role.as_deref(),
                                unlisted: feed == Feed::Newest,
                            },
                        )? {
                            Stored::New(headers, imported) => (headers, imported),
                            Stored::SentHere(thread_id) => {
                                touched.extend(thread_id);
                                continue;
                            }
                            Stored::Leaving | Stored::Unwanted => continue,
                        };
                        if let Some(sorter) = &sorter {
                            if deliver(
                                &tx,
                                &mut importer,
                                sorter,
                                live_since,
                                item,
                                &headers,
                                &imported,
                            )? {
                                waiting.push(imported.message_id);
                            }
                        } else {
                            keep_history(&tx, &importer, &headers, &imported)?;
                        }
                    }
                    ItemChange::Deleted { id } => {
                        // Only what the server deleted where it had it: a
                        // message that moved keeping its id is in another
                        // folder now. A move whose answer never came may
                        // be why, and its next try finds the message.
                        if let Some(kept) = repo::ews::message(&tx, account_id, &id)?
                            && repo::ews::server_folder(&tx, &kept)? == Some(folder.id)
                            && !repo::actions::has_unsure_move(&tx, kept.id)?
                        {
                            removed.extend(repo::ews::forget(&tx, kept.id)?);
                        }
                    }
                    ItemChange::ReadChanged { id, read } => {
                        if let Some(kept) = repo::ews::message(&tx, account_id, &id)?
                            && repo::ews::set_read(&tx, &kept, read)?
                        {
                            // Read on another device, where the server sent
                            // the read receipt or that device declined it.
                            if read {
                                repo::messages::mark_receipt_handled(&tx, kept.id)?;
                            }
                            touched.extend(kept.thread_id);
                        }
                    }
                }
            }
            // Those that are here wait to be asked about.
            for id in left_out {
                if let Some(kept) = repo::ews::message(&tx, account_id, &id)? {
                    repo::ews::set_unlisted(&tx, kept.id, true)?;
                }
            }
            // The threads of new mail are recomputed as it's inserted.
            let mut others = Vec::new();
            for thread_id in touched.into_iter().chain(removed.thread_ids) {
                if !others.contains(&thread_id) {
                    repo::threads::recompute(&tx, thread_id)?;
                    others.push(thread_id);
                }
            }
            let (mut thread_ids, notified) = importer.finish(&tx)?;
            for thread_id in others {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            if feed == Feed::Changes {
                repo::ews::set_item_state(&tx, folder.id, &state)?;
            }
            tx.commit()?;
            Ok(Some((thread_ids, notified, removed.paths, waiting)))
        })
        .await?;
    let Some((thread_ids, notified, paths, waiting)) = applied else {
        return Ok(None);
    };
    let news = !thread_ids.is_empty();
    publish(ctx, thread_ids, paths).await;
    delivered(ctx, config, client, proves, notified, waiting).await?;
    Ok(Some(news))
}

/// Where a message of the server's that isn't here goes.
struct Place<'a> {
    folder_id: i64,
    role: Option<&'a str>,
    /// The folder's listing or its changes have still to name it.
    unlisted: bool,
}

/// What became of a message of the server's that wasn't here.
enum Stored {
    New(
        Box<crate::mime::ParsedHeaders>,
        crate::sync::ingest::Imported,
    ),
    /// It's the server's copy of mail sent from here, in this thread.
    SentHere(Option<i64>),
    /// It's a draft sent from here, whose copy in Drafts goes.
    Leaving,
    /// Its sender is blocked, so it went to Spam.
    Unwanted,
}

/// Keeps `item`, which the server has as `id` in `place` and which isn't
/// here, as its headers.
fn store_new(
    tx: &rusqlite::Transaction,
    importer: &mut Importer,
    account_id: i64,
    id: &str,
    item: &Item,
    place: Place<'_>,
) -> Result<Stored> {
    let Place {
        folder_id,
        role,
        unlisted,
    } = place;
    if repo::ews::deletion_queued(tx, account_id, id)?
        || (item.is_draft && repo::ews::uploading_draft(tx, account_id, id)?)
    {
        return Ok(Stored::Leaving);
    }
    let headers = item.headers();
    // The copy the server filed of mail sent from here is that mail, found
    // by its Message-ID.
    if role == Some(roles::SENT)
        && let Some(message_id) = headers.message_id.as_deref()
        && let Some(original) = repo::ews::sent_original(tx, account_id, folder_id, message_id)?
    {
        repo::sent_drafts::note_arrived(tx, original)?;
        repo::ews::set_message_id(tx, original, id)?;
        let kept = repo::ews::message(tx, account_id, id)?;
        if let Some(kept) = &kept {
            repo::ews::keep_message(tx, kept, folder_id, item.is_read, item.flagged())?;
        }
        if unlisted {
            repo::ews::set_unlisted(tx, original, true)?;
        }
        return Ok(Stored::SentHere(kept.and_then(|kept| kept.thread_id)));
    }
    let imported = importer.insert(
        tx,
        &headers,
        &Delivery {
            folder_id,
            folder_role: role,
            uid: None,
            received_ms: item.received_ms,
            seen: item.is_read,
            flagged: item.flagged(),
            draft: item.is_draft,
            has_attachments: item.has_attachments,
            size: item.size,
            // Answered by another client, the receipt isn't asked about
            // here.
            receipt_handled: item.receipt_answered(),
        },
    )?;
    repo::ews::set_message_id(tx, imported.message_id, id)?;
    if unlisted {
        repo::ews::set_unlisted(tx, imported.message_id, true)?;
    }
    if let Some(key) = &item.graph_draft_key {
        tx.execute(
            "UPDATE messages SET graph_draft_key = ?2 WHERE id = ?1",
            params![imported.message_id, key],
        )?;
    }
    repo::threads::recompute(tx, imported.thread_id)?;
    repo::search::index_message(tx, imported.message_id)?;
    // Mail from a blocked sender goes to Spam as it arrives, silently.
    if crate::turn_away(tx, imported.message_id)? {
        return Ok(Stored::Unwanted);
    }
    Ok(Stored::New(Box::new(headers), imported))
}

/// Takes in `item`, just stored, as mail that arrives rather than history:
/// rules sort it, and it's announced if the server received it in the Inbox
/// after this worker started, at `live_since`. What the worker catches up on
/// stays silent. Whoever stores new mail, the sync or a search, delivers it.
/// Returns whether its rules wait for its body, which [`delivered`] fetches
/// once it's stored.
fn deliver(
    tx: &rusqlite::Transaction,
    importer: &mut Importer,
    sorter: &crate::rules::Sorter,
    live_since: i64,
    item: &Item,
    headers: &crate::mime::ParsedHeaders,
    imported: &crate::sync::ingest::Imported,
) -> Result<bool> {
    // What rules file away or mark read stays silent.
    let sorted = sorter.arrived(
        tx,
        imported.message_id,
        crate::rules::Arrival {
            headers: item
                .transport_headers
                .as_deref()
                .map(|block| sorter.header_fields(block.as_bytes())),
            text: None,
            // The server says whether it has files.
            attachments_known: true,
            keywords: Vec::new(),
        },
    )?;
    if !sorted.unwanted {
        importer.learn_contacts(tx, headers, imported)?;
    }
    let arrived = imported.folder_role.as_deref() == Some(roles::INBOX)
        && item.received_ms.is_some_and(|at| at >= live_since);
    if sorted.waiting {
        importer.hold(tx, imported, arrived && !sorted.ignored)?;
    } else {
        importer.announce(tx, imported, arrived && !sorted.silent())?;
    }
    Ok(sorted.waiting)
}

/// Takes in mail just stored as history, which rules leave as it is and
/// nothing tells of.
fn keep_history(
    tx: &rusqlite::Transaction,
    importer: &Importer,
    headers: &crate::mime::ParsedHeaders,
    imported: &crate::sync::ingest::Imported,
) -> Result<()> {
    crate::ignored_mail::found(tx, imported.message_id)?;
    importer.learn_contacts(tx, headers, imported)
}

/// Ends the delivery of new mail once it's stored: ends the sends that a copy
/// in Sent or the Inbox `proves`, tells of the threads `notified`, and fetches
/// the bodies that rules wait for.
async fn delivered(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    proves: bool,
    notified: Vec<i64>,
    waiting: Vec<i64>,
) -> Result<()> {
    // A copy of what may have gone out proves that it did.
    if proves {
        crate::queue::arrived::end_sends(ctx, config.id).await;
    }
    if !notified.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id: config.id,
            thread_ids: notified,
        });
    }
    fetch_waiting_bodies(ctx, config, client, waiting).await
}

/// Fetches, now, the bodies that new mail's rules wait for (#238). Storing
/// a body goes on with its rules. One that doesn't come leaves its rules to
/// settle without it (see `settle_waiting_rules`).
async fn fetch_waiting_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    waiting: Vec<i64>,
) -> Result<()> {
    for message_id in waiting {
        client.signed_in().await?;
        // A large one may take long on a slow connection.
        let fetch = fetch_body(ctx, config, client, message_id, BodyFetch::Open);
        match progress::own_limits(fetch).await {
            Ok(thread_ids) => {
                if !thread_ids.is_empty() {
                    ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
                }
            }
            Err(error) if about_the_message(&error) => {
                tracing::warn!(account_id = config.id, message_id, %error, "Exchange: a body for rules didn't download");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The server gives a draft a new version on every edit. Only versions are
/// compared then, since the user can edit the local subject too. A draft kept
/// by an earlier version of the app can have none.
pub(crate) fn content_changed(kept: &KeptMessage, item: &Item) -> bool {
    if kept.is_draft && kept.graph_draft_key.is_some() {
        return kept.graph_draft_key != item.graph_draft_key;
    }
    (!kept.edited_here && !kept.own_subject && kept.subject != item.headers().subject)
        || (kept.is_draft && kept.size != item.size)
}

/// Whether the server's draft `item` still is what was last read of it as
/// `kept`, though its version differs: a change from here whose answer never
/// came gave it another one, as an edit in another app does. A draft whose text
/// was never read here can't be told.
pub(crate) async fn same_draft(client: &Mailbox, kept: &KeptMessage, item: &Item) -> Result<bool> {
    let Some(path) = &kept.raw_path else {
        return Ok(false);
    };
    let Ok(read) = crate::file_io::read(path, MAX_MESSAGE_BYTES, "kept draft").await else {
        return Ok(false);
    };
    let there = match download(client, &item.id, item.size).await {
        Err(error) if about_the_message(&error) => return Ok(false),
        there => there?,
    };
    // Parsing a large message takes a while.
    crate::tasks::spawn_blocking(move || {
        let (Ok(read_mail), Ok(there_mail)) = (
            crate::mime::parse_message(&read),
            crate::mime::parse_message(&there),
        ) else {
            return false;
        };
        same_content(&read_mail, &there_mail)
            && same_files((&read, &read_mail), (&there, &there_mail))
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))
}

/// Whether two copies of a draft say the same to the same people. The server
/// writes the rest anew each time, such as what divides the parts. What is in
/// the files is for [`same_files`].
fn same_content(one: &ParsedBody, other: &ParsedBody) -> bool {
    let (from, to) = (&one.headers, &other.headers);
    let files = |body: &ParsedBody| {
        let files = body.attachments.iter().map(|file| {
            let (name, kind) = (file.filename.clone(), file.mime_type.clone());
            (name, kind, file.size, file.content_id.clone())
        });
        files.collect::<Vec<_>>()
    };
    from.subject == to.subject
        && from.from == to.from
        && (&from.to, &from.cc, &from.bcc) == (&to.to, &to.cc, &to.bcc)
        && from.reply_to == to.reply_to
        && (&one.text, &one.html, &one.written) == (&other.text, &other.html, &other.written)
        && one.calendar_parts == other.calendar_parts
        && files(one) == files(other)
}

/// Whether the files of two copies of a draft, each its message and what was
/// read of it, hold the same.
fn same_files(one: (&[u8], &ParsedBody), other: (&[u8], &ParsedBody)) -> bool {
    let bytes = |raw: &[u8], file: &ParsedAttachment| {
        crate::mime::extract_attachment(raw, &file.part_id).map(|(bytes, _)| bytes)
    };
    let mut files = one.1.attachments.iter().zip(&other.1.attachments);
    files.all(|(file, there)| {
        matches!((bytes(one.0, file), bytes(other.0, there)), (Ok(one), Ok(other)) if one == other)
    })
}

/// The message `id` as the server has it now, or `None` when it's gone or
/// can't be read.
pub(crate) async fn item_now(client: &Mailbox, id: &str) -> Result<Option<Item>> {
    match client {
        Mailbox::Graph(graph) => match graph.item(id).await {
            Ok(item) => Ok(Some(item)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        },
        Mailbox::Ews(ews) => {
            let wanted = [(id.to_owned(), ItemKind::Message)];
            Ok(read_items(ews, &wanted).await?.remove(id))
        }
    }
}

/// The properties of the items `wanted`, by their ids. Items gone since, or
/// whose properties can't be read, are left out.
pub(crate) async fn read_items(
    client: &Client,
    wanted: &[(String, ItemKind)],
) -> Result<HashMap<String, Item>> {
    let mut items = HashMap::new();
    let mut retry = Vec::new();
    for kind in [ItemKind::Message, ItemKind::Post, ItemKind::Item] {
        let ids = wanted
            .iter()
            .filter(|(_, wanted)| *wanted == kind)
            .map(|(id, _)| id.clone())
            .chain(if kind == ItemKind::Item {
                std::mem::take(&mut retry)
            } else {
                Vec::new()
            })
            .collect::<Vec<_>>();
        for batch in ids.chunks(BATCH) {
            for (id, answer) in batch.iter().zip(client.items(kind, batch).await?) {
                match answer {
                    Ok(item) => {
                        items.insert(id.clone(), item);
                    }
                    Err(problem) if problem.code() == ITEM_NOT_FOUND => {}
                    // A kind with fewer properties than its element said,
                    // which is read again as an item of no particular kind.
                    Err(problem)
                        if problem.code() == INVALID_PROPERTY && kind != ItemKind::Item =>
                    {
                        retry.push(id.clone());
                    }
                    Err(problem) if unreadable(&problem) || problem.code() == INVALID_PROPERTY => {
                        tracing::warn!(
                            code = problem.code(),
                            "Exchange: an item's properties couldn't be read"
                        );
                    }
                    Err(problem) => return Err(client.error(problem)),
                }
            }
        }
    }
    Ok(items)
}

fn unreadable(problem: &Problem) -> bool {
    UNREADABLE.contains(&problem.code())
}

/// Reads the unread counts of `folders`, whose mail is all here, so the
/// unread mail only on the server is known.
async fn sync_counts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    folders: &[SyncedFolder],
    counted: &mut HashSet<i64>,
) -> Result<()> {
    let mut counts = Vec::new();
    let mut done = Vec::new();
    let mut failed = None;
    match client {
        Mailbox::Graph(graph) => {
            let ids = folders.iter().map(|folder| folder.ews_id.as_str());
            let answers = graph.unread_counts(&ids.collect::<Vec<_>>()).await?;
            for (folder, answer) in folders.iter().zip(answers) {
                match answer {
                    Ok(unread) => counts.push((folder.id, unread)),
                    Err(CoreError::NotFound(_)) => {}
                    // The wait it asks for matters more than what else failed.
                    Err(error @ CoreError::RateLimited { .. }) => {
                        failed = Some(error);
                        continue;
                    }
                    Err(error) => {
                        failed.get_or_insert(error);
                        continue;
                    }
                }
                done.push(folder.id);
            }
        }
        Mailbox::Ews(client) => {
            for batch in folders.chunks(BATCH) {
                let ids = batch
                    .iter()
                    .map(|folder| folder.ews_id.clone())
                    .collect::<Vec<_>>();
                for (folder, answer) in batch.iter().zip(client.unread_counts(&ids).await?) {
                    match answer {
                        Ok(unread) => counts.push((folder.id, unread)),
                        Err(problem) if problem.code() == FOLDER_NOT_FOUND => {}
                        Err(problem) => return Err(client.error(problem)),
                    }
                }
            }
            done.extend(folders.iter().map(|folder| folder.id));
        }
    }
    let account_id = config.id;
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed = false;
            for (folder_id, unread) in counts {
                changed |= repo::folders::set_server_unseen(&tx, folder_id, unread)?;
            }
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    if changed {
        ctx.bus
            .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
    }
    counted.extend(done);
    failed.map_or(Ok(()), Err)
}

/// Removes the files of mail that went, and tells the app of the threads
/// that changed.
pub(crate) async fn publish(ctx: &SyncCtx, thread_ids: Vec<i64>, paths: Vec<String>) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
}

/// What fetching a body needs to know of a message.
struct Remote {
    ews_id: String,
    size: Option<i64>,
    cached: bool,
}

async fn remote(ctx: &SyncCtx, account_id: i64, message_id: i64) -> Result<Remote> {
    ctx.db
        .read(move |conn| {
            conn.query_row(
                "SELECT ews_id, size, body_state = 'cached' FROM messages
                 WHERE id = ?1 AND account_id = ?2 AND ews_id IS NOT NULL",
                params![message_id, account_id],
                |row| {
                    Ok(Remote {
                        ews_id: row.get(0)?,
                        size: row.get(1)?,
                        cached: row.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("Exchange message {message_id}")))
        })
        .await
}

/// The whole message `ews_id`, whose size the server said is `size`, as
/// Exchange writes it out.
pub(crate) async fn download(client: &Mailbox, ews_id: &str, size: Option<i64>) -> Result<Vec<u8>> {
    let too_large = || CoreError::ResponseTooLarge {
        context: "Exchange message",
        max_bytes: MAX_MESSAGE_BYTES,
    };
    if size.is_some_and(|size| usize::try_from(size).map_or(true, |size| size > MAX_MESSAGE_BYTES))
    {
        return Err(too_large());
    }
    let client = match client {
        Mailbox::Graph(graph) => return graph.mime(ews_id, MAX_MESSAGE_BYTES).await,
        Mailbox::Ews(ews) => ews,
    };
    let raw = match client.mime(ews_id).await? {
        Ok(raw) => raw,
        Err(problem) if problem.code() == ITEM_NOT_FOUND => {
            return Err(CoreError::NotFound(
                "the message is no longer on the server".into(),
            ));
        }
        Err(problem) if unreadable(&problem) => {
            return Err(CoreError::Mime(format!(
                "the server couldn't write out the message ({})",
                problem.code()
            )));
        }
        Err(problem) => return Err(client.error(problem)),
    };
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(too_large());
    }
    Ok(raw)
}

/// A message that was downloaded and parsed, and isn't stored yet.
struct FetchedBody {
    message_id: i64,
    ews_id: String,
    /// Its size, when the server hadn't said it.
    size: Option<i64>,
    bytes: usize,
    path: std::path::PathBuf,
    parsed: ParsedBody,
    calendar_events: Vec<String>,
}

/// Fetch the whole message and resume any rules waiting for it.
async fn fetch_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    message_id: i64,
    fetch: BodyFetch,
) -> Result<Vec<i64>> {
    match download_body(ctx, config, client, message_id, fetch, LARGEST_AHEAD).await? {
        Some(body) => store_fetched(ctx, config, vec![body]).await,
        None => Ok(Vec::new()),
    }
}

/// Fetch the whole message, unless it's here already. Ahead of time it comes
/// up to a size of `most`.
async fn download_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    message_id: i64,
    fetch: BodyFetch,
    most: i64,
) -> Result<Option<FetchedBody>> {
    let account_id = config.id;
    let message = remote(ctx, account_id, message_id).await?;
    if message.cached && !matches!(fetch, BodyFetch::Refresh) {
        return Ok(None);
    }
    let raw = match (client, fetch) {
        (Mailbox::Graph(graph), BodyFetch::Background) => {
            match graph.mime_ahead(&message.ews_id, most as usize).await {
                Err(CoreError::ResponseTooLarge { .. }) if most == LARGEST_AHEAD => {
                    // Remember a lower bound to avoid repeatedly fetching the
                    // same prefix. Opening the message records its exact size.
                    ctx.db.write(move |conn| {
                        conn.execute(
                            "UPDATE messages SET size = ?3 WHERE id = ?1 AND ews_id = ?2 AND body_state = 'none'",
                            params![message_id, message.ews_id, LARGEST_AHEAD + 1],
                        )?;
                        Ok(())
                    }).await?;
                    return Ok(None);
                }
                result => result?,
            }
        }
        _ => download(client, &message.ews_id, message.size).await?,
    };
    let graph_size = matches!(client, Mailbox::Graph(_)).then_some(raw.len() as i64);
    // Parsing a large message takes a while.
    let (parsed, raw) = crate::tasks::spawn_blocking(move || (ingest::parse_or_text(&raw), raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?;
    let calendar_events = ingest::calendar_parts(&parsed);
    let path = crate::mail_files::write(
        &ctx.paths,
        account_id,
        &format!("{message_id}.ews.eml"),
        &raw,
        "Exchange message cache",
    )
    .await?;
    Ok(Some(FetchedBody {
        message_id,
        ews_id: message.ews_id,
        size: graph_size,
        bytes: raw.len(),
        path,
        parsed,
        calendar_events,
    }))
}

/// Store downloaded messages in one transaction, and resume the rules that
/// waited for them. Returns the conversations that changed.
async fn store_fetched(
    ctx: &SyncCtx,
    config: &AccountConfig,
    bodies: Vec<FetchedBody>,
) -> Result<Vec<i64>> {
    if bodies.is_empty() {
        return Ok(Vec::new());
    }
    let account_id = config.id;
    let (thread_ids, fresh, stored, gone) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed = std::collections::BTreeSet::new();
            let mut recompute = std::collections::BTreeSet::new();
            let (mut fresh, mut stored, mut gone) = (Vec::new(), Vec::new(), Vec::new());
            for body in bodies {
                let message_id = body.message_id;
                // The message may have gone, or come again, while it
                // downloaded.
                let current = tx
                    .query_row(
                        "SELECT thread_id FROM messages WHERE id = ?1 AND ews_id = ?2",
                        params![message_id, body.ews_id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?;
                let Some(thread_id) = current else {
                    gone.push(body.path);
                    continue;
                };
                if let Some(size) = body.size {
                    tx.execute(
                        "UPDATE messages SET size = ?2 WHERE id = ?1",
                        params![message_id, size],
                    )?;
                }
                let path = body.path.to_string_lossy();
                changed.extend(ingest::store_body_unindexed(
                    &tx,
                    message_id,
                    &path,
                    &body.parsed,
                )?);
                // Rules that waited for this body go on (#238).
                if let Some(resumed) = crate::rules::resume(&tx, message_id)?
                    && resumed.announced
                {
                    fresh.push(resumed.thread_id);
                }
                recompute.extend(thread_id);
                stored.push((message_id, body.calendar_events));
            }
            for thread_id in &recompute {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            repo::search::index_messages(
                &tx,
                stored.iter().map(|(message_id, _)| *message_id).collect(),
            )?;
            changed.extend(recompute);
            tx.commit()?;
            let changed: Vec<i64> = changed.into_iter().collect();
            Ok((changed, fresh, stored, gone))
        })
        .await?;
    for path in gone {
        let _ = tokio::fs::remove_file(path).await;
    }
    if !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh,
        });
    }
    // The messages show without their invitations' cards if this fails.
    if let Err(error) =
        ingest::store_calendar_events(ctx, account_id, stored, ingest::Arrival::Received).await
    {
        tracing::warn!(account_id, %error, "could not record the invitations of Exchange messages");
    }
    Ok(thread_ids)
}

/// The body worker's client, made when first needed.
async fn body_client<'a>(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &'a mut Option<Mailbox>,
) -> Result<&'a Mailbox> {
    if client.is_none() {
        *client = Some(Mailbox::open(ctx, config).await?);
    }
    Ok(client.as_ref().expect("the client was made above"))
}

/// Fetch a body a reader asked for.
async fn open_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &mut Option<Mailbox>,
    message_id: i64,
) -> Result<Vec<i64>> {
    let connected = body_client(ctx, config, client).await?;
    fetch_body(ctx, config, connected, message_id, BodyFetch::Open).await
}

/// Whether an error is about one message, which leaves the connection as
/// it was.
fn about_the_message(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::NotFound(_) | CoreError::Mime(_) | CoreError::ResponseTooLarge { .. }
    )
}

/// Opens messages and their attachments, and searches the server, each with
/// a client of its own, so they never wait behind a sync or each other.
async fn body_actor(ctx: SyncCtx, config: AccountConfig, rx: mpsc::Receiver<PriorityFetchCmd>) {
    let (searches, asked) = mpsc::channel(4);
    tokio::select! {
        () = search::run(ctx.clone(), config.clone(), asked) => {}
        () = open_mail(ctx, config, rx, searches) => {}
    }
}

/// Opens messages and their attachments, and hands searches on to `searches`.
async fn open_mail(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<PriorityFetchCmd>,
    searches: mpsc::Sender<search::Request>,
) {
    let mut client = None;
    while let Some(command) = rx.recv().await {
        match command {
            PriorityFetchCmd::Body(message_id) => {
                let open = open_body(&ctx, &config, &mut client, message_id);
                let mut fetched = large_step(open).await;
                if fetched.is_ok()
                    && !body_failures::still_claimed(&ctx, vec![message_id])
                        .await
                        .is_empty()
                {
                    let open = open_body(&ctx, &config, &mut client, message_id);
                    fetched = large_step(open).await;
                }
                let failure = match fetched {
                    Ok(thread_ids) if !thread_ids.is_empty() => {
                        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
                        continue;
                    }
                    Ok(_) => BodyFailure::Failed,
                    Err(error) => {
                        if !about_the_message(&error) {
                            client = None;
                        }
                        tracing::warn!(account_id = config.id, message_id, %error, "Exchange body fetch failed");
                        BodyFailure::of(&error)
                    }
                };
                body_failures::release_all(&ctx, config.id, [message_id], failure).await;
            }
            PriorityFetchCmd::Attachment {
                attachment_id,
                mut complete,
            } => {
                let fetch = fetch_attachment(&ctx, &config, &mut client, attachment_id);
                // One nobody waits for anymore makes way for the next.
                let fetched = tokio::select! {
                    fetched = large_step(fetch) => fetched,
                    () = complete.closed() => continue,
                };
                let result = fetched.map_err(|error| {
                    if !about_the_message(&error) {
                        client = None;
                    }
                    error.to_string()
                });
                let _ = complete.send(result.map(Into::into));
            }
            PriorityFetchCmd::Search {
                tree,
                cursor,
                limit,
                complete,
            } => {
                let request = search::Request {
                    tree,
                    cursor,
                    limit,
                    until: tokio::time::Instant::now() + search::SEARCH_TIME,
                    complete,
                };
                // Opening never waits for room among the searches.
                if let Err(refused) = searches.try_send(request) {
                    let _ = refused
                        .into_inner()
                        .complete
                        .send(Err("the mail reader is busy".into()));
                }
            }
        }
    }
}

/// An attachment, read from its message's stored file, which downloads
/// first when it isn't here.
async fn fetch_attachment(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &mut Option<Mailbox>,
    attachment_id: i64,
) -> Result<Vec<u8>> {
    let (message_id, part_id, raw_path) = ctx
        .db
        .read(move |conn| {
            conn.query_row(
                "SELECT a.message_id, a.part_id, m.raw_path FROM attachments a
                 JOIN messages m ON m.id = a.message_id WHERE a.id = ?1",
                params![attachment_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .map_err(Into::into)
        })
        .await?;
    let part_id = part_id.ok_or_else(|| CoreError::NotFound("attachment MIME part".into()))?;
    let cached = match raw_path {
        Some(path) => crate::file_io::read(path, MAX_MESSAGE_BYTES, "cached Exchange message")
            .await
            .ok(),
        None => None,
    };
    let raw = match cached {
        Some(raw) => raw,
        None => {
            let connected = body_client(ctx, config, client).await?;
            fetch_body(ctx, config, connected, message_id, BodyFetch::Refresh).await?;
            let path = ctx
                .db
                .read(move |conn| {
                    repo::messages::get_row(conn, message_id)?
                        .and_then(|row| row.raw_path)
                        .ok_or_else(|| CoreError::NotFound("cached Exchange message".into()))
                })
                .await?;
            crate::file_io::read(path, MAX_MESSAGE_BYTES, "cached Exchange message").await?
        }
    };
    crate::mime::extract_attachment(&raw, &part_id).map(|(bytes, _)| bytes)
}

#[cfg(test)]
#[path = "exchange_tests.rs"]
mod tests;
