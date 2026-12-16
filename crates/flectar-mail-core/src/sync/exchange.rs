//! The sync of an Exchange account's mail over Exchange Web Services
//! (#809): the folder tree under the root of the folders the user sees, with
//! the folders for each purpose found by their well-known ids, then the
//! changes in each folder, then the messages' bodies ahead of time. Changes
//! made here go to the server before and after each pass, and at once when
//! they're queued (see [`crate::sync::exchange_actions`]); sends go out
//! through the account's submission worker.
//!
//! Folders and items sync as Microsoft describes in "Mailbox synchronization
//! and EWS in Exchange": SyncFolderHierarchy and SyncFolderItems with ids
//! alone, then GetFolder and GetItem for the properties, ten at a time, and
//! each page's sync state saved with what the page changed. Exchange gives
//! an item a new id when it moves to another folder, so a move reads as a
//! deletion in one folder and a new message in the other. Messages are never
//! matched by their Message-ID, which copies of one message share.

use crate::accounts::credentials::{self, Slot};
use crate::db::repo::{
    self,
    ews::{KeptMessage, PlacedFolder, Removed, SyncedFolder, TreeFolder},
};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::exchange::mail::{
    BATCH, ItemChange, ItemKind, ItemPage, MAX_MESSAGE_BYTES, SYNC_ISSUES, WELL_KNOWN,
};
use crate::exchange::{Client, Credentials, Endpoint, Problem, Tokens};
use crate::models::{AccountConfig, AuthKind, DownloadPolicy, MailProtocol, now_ms, roles};
use crate::oauth::tokens::TokenProvider;
use crate::sync::engine::{
    FolderChecks, PauseEnd, PriorityFetchCmd, SyncCmd, SyncCtx, caught_up, check_interval,
    note_limit, record_content_failure_details, reserve_background_body_bytes, set_state,
    set_state_error, wait_for_turn, wait_out_pause,
};
use crate::sync::ingest::{self, Delivery, Importer};
use crate::sync::pacing;
use futures::FutureExt;
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

/// Pages of item changes one folder reads in a pass before the next folder
/// has its turn, so a folder that lists thousands of messages keeps the
/// Inbox waiting for no more than 2,048 of them.
const PAGES_PER_PASS: usize = 4;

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
) -> Vec<tokio::task::JoinHandle<()>> {
    debug_assert_eq!(config.mail_protocol, MailProtocol::Exchange);
    vec![
        crate::net::timeouts::spawn(actor(
            ctx.clone(),
            config.clone(),
            rx,
            settings_rx,
            folder_checks,
        )),
        crate::net::timeouts::spawn(body_actor(ctx, config, body_rx)),
    ]
}

/// A client of the web services of the Exchange account `config`.
pub(crate) async fn connect(ctx: &SyncCtx, config: &AccountConfig) -> Result<Client> {
    let endpoint = Endpoint {
        url: config.ews_url.clone(),
        trusted_certificate_pem: config.settings.connection.trusted_certificate_pem.clone(),
        owner: config.proxy_owner(),
    };
    if config.auth_kind == AuthKind::Oauth2 {
        let tokens = AccountTokens {
            tokens: ctx.tokens.clone(),
            account_id: config.id,
            provider: config.provider,
        };
        return Client::with_tokens(&endpoint, Arc::new(tokens));
    }
    let password =
        credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password).await?;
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
/// folders, which never change, once read.
struct Session {
    client: Client,
    folders: Option<WellKnown>,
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
) {
    let mut waiters = Vec::new();
    // Waits after failures other than the server asking to wait. Those the
    // account's pace keeps.
    let mut backoff = pacing::Backoff::default();
    // Mail that came in before this worker started is caught up on silently.
    let live_since = ingest::live_since(now_ms());
    // The folders whose unread count was read since the worker started.
    let mut counted = HashSet::new();
    // Kept from one pass to the next. A failed pass makes the next one
    // connect again.
    let mut session: Option<Session> = None;
    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, config.id, &mut rx, &mut waiters).await {
        return;
    }
    loop {
        // Keep a wait the server asked for.
        if wait_out_pause(&ctx, config.id, &mut rx, &mut waiters).await == PauseEnd::Shutdown {
            return;
        }
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                SyncCmd::Shutdown => return,
                SyncCmd::SyncNow {
                    complete: Some(done),
                } => waiters.push(done),
                _ => {}
            }
        }
        // The account's settings as they are now. A folder synced again
        // goes on from where it was, so nothing more is needed for one.
        let before = std::mem::replace(&mut config.settings, settings.borrow_and_update().clone());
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
        let outcome = async {
            let mut session = match reused {
                Some(session) => session,
                None => Session {
                    client: connect(&ctx, &config).await?,
                    folders: None,
                },
            };
            let started = now_ms();
            set_state(&ctx, config.id, "syncing").await;
            // Changes made here reach the server before its changes are
            // read, so the pass reads what they made.
            run_actions(&ctx, &config, &session.client).await?;
            let pass = sync_mail(
                &ctx,
                &config,
                &mut session,
                live_since,
                &checks,
                &mut counted,
            )
            .await?;
            if pass.inbox_current {
                caught_up(&ctx, config.id, started).await;
            }
            crate::sync::engine::settle_waiting_rules(&ctx, config.id).await;
            // Those that rules queued on mail the pass brought, and those
            // made meanwhile.
            run_actions(&ctx, &config, &session.client).await?;
            Ok::<_, CoreError>((session, pass))
        }
        .await;
        // The next check as the account's settings say, varied a little so
        // accounts don't check together; none when it checks only when asked.
        let interval = check_interval(&ctx.db, &config.settings).await;
        let (connected, delay) = match outcome {
            Ok((session, pass)) => {
                backoff.reset();
                ctx.pace.account(config.id).reached();
                set_state(&ctx, config.id, "idle").await;
                ctx.bus.emit(CoreEvent::NetworkState { online: true });
                finish_waiters(&mut waiters, Ok(()));
                // Folders checked that have more to read go on in the next
                // pass, which comes at once while any folder has more.
                folder_checks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(pass.unfinished_checks);
                let delay = if pass.more {
                    Some(std::time::Duration::ZERO)
                } else {
                    interval.map(pacing::varied)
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
                        finish_waiters(&mut waiters, Err(error.to_string()));
                        (None, interval.map(pacing::varied))
                    }
                    error @ CoreError::RateLimited { .. } => {
                        // The wait at the top answers the checks waiting for
                        // this one.
                        tracing::warn!(account_id = config.id, %error, "Exchange: the server asked to wait");
                        note_limit(&ctx, config.id, &error);
                        continue;
                    }
                    error => {
                        let message = error.to_string();
                        set_state_error(&ctx, config.id, "offline", &message).await;
                        ctx.bus.emit(CoreEvent::NetworkState { online: false });
                        finish_waiters(&mut waiters, Err(message));
                        // Never later than the next check would be.
                        let retry = backoff.after(&error).duration;
                        (
                            None,
                            Some(interval.map_or(retry, |interval| interval.min(retry))),
                        )
                    }
                }
            }
        };
        let deadline = tokio::time::sleep(delay.unwrap_or(std::time::Duration::MAX));
        tokio::pin!(deadline);
        // Bodies download in idle time, one at a time, and give way as soon
        // as anything else needs the worker.
        let mut downloading = connected.is_some();
        loop {
            let wake = next_wake(&mut rx, &mut settings, &mut waiters, deadline.as_mut());
            let wake = match &connected {
                Some(session) if downloading => match wake.now_or_never() {
                    Some(wake) => wake,
                    None => {
                        downloading = match download_ahead(&ctx, &config, &session.client).await {
                            Ok(more) => more,
                            Err(error) => {
                                tracing::warn!(account_id = config.id, %error, "Exchange body download failed; retrying after the next sync");
                                note_limit(&ctx, config.id, &error);
                                false
                            }
                        };
                        continue;
                    }
                },
                _ => wake.await,
            };
            match wake {
                Wake::Shutdown => return,
                Wake::Sync => break,
                // Changes made here go out at once, without a pass, over the
                // pass's connection. A failure leaves them to the next pass,
                // which starts with them.
                Wake::Actions => match &connected {
                    Some(session) => {
                        if let Err(error) = run_actions(&ctx, &config, &session.client).await {
                            tracing::warn!(account_id = config.id, %error, "Exchange changes failed; retrying with a sync");
                            break;
                        }
                    }
                    None => break,
                },
            }
        }
        session = connected;
    }
}

enum Wake {
    Shutdown,
    Sync,
    /// Changes were queued here.
    Actions,
}

/// Carries out the changes queued on the account's mail, all that are due,
/// but its sends, which its submission worker makes.
async fn run_actions(ctx: &SyncCtx, config: &AccountConfig, client: &Client) -> Result<()> {
    loop {
        let slice = crate::queue::execute_due_on_exchange(ctx, config, client).await?;
        if !slice.due_remaining || slice.processed == 0 {
            return Ok(());
        }
    }
}

/// Waits for the next reason to sync: a command, a settings change or the
/// sync interval.
async fn next_wake(
    rx: &mut mpsc::Receiver<SyncCmd>,
    settings: &mut watch::Receiver<crate::models::AccountSettings>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    deadline: Pin<&mut tokio::time::Sleep>,
) -> Wake {
    tokio::select! {
        command = rx.recv() => match command {
            None | Some(SyncCmd::Shutdown) => Wake::Shutdown,
            Some(SyncCmd::SyncNow { complete: Some(done) }) => {
                waiters.push(done);
                Wake::Sync
            }
            Some(SyncCmd::RunActions) => Wake::Actions,
            Some(_) => Wake::Sync,
        },
        _ = settings.changed() => Wake::Sync,
        _ = deadline => Wake::Sync,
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
    /// The Inbox has all the mail the server had when the pass started.
    inbox_current: bool,
    /// Folders left out that were checked and have more to read.
    unfinished_checks: Vec<i64>,
}

/// One pass: the folder tree, then each folder this device syncs, the Inbox
/// first, and those left out that `checks` names (#253), then the unread
/// counts of the folders that changed.
async fn sync_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    live_since: i64,
    checks: &HashSet<i64>,
    counted: &mut HashSet<i64>,
) -> Result<Pass> {
    let known = match &session.folders {
        Some(known) => known.clone(),
        None => {
            let known = well_known(&session.client).await?;
            session.folders = Some(known.clone());
            known
        }
    };
    let client = &session.client;
    sync_folders(ctx, config, client, &known).await?;
    let account_id = config.id;
    let folders = ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id))
        .await?;
    let places = folders
        .iter()
        .map(|folder| (folder.ews_id.clone(), (folder.id, folder.role.clone())))
        .collect::<HashMap<_, _>>();
    let cutoff = config.settings.mail_history.cutoff_ms_at(now_ms());
    let mut pass = Pass::default();
    let mut to_count = Vec::new();
    for folder in folders {
        let synced = repo::folders::always_synced(&folder.path, folder.role.as_deref())
            || !config.settings.unsynced_folders.contains(&folder.path);
        if !synced && !checks.contains(&folder.id) {
            continue;
        }
        let read = sync_items(
            ctx,
            config,
            client,
            &places,
            folder.clone(),
            cutoff,
            live_since,
        )
        .await?;
        if read.more {
            pass.more = true;
            if !synced {
                pass.unfinished_checks.push(folder.id);
            }
        }
        if read.current {
            if folder.role.as_deref() == Some(roles::INBOX) {
                pass.inbox_current = true;
            }
            if read.changed || !counted.contains(&folder.id) {
                to_count.push(folder);
            }
        }
    }
    // The counts only explain the badges, so they never fail a sync.
    if !to_count.is_empty() {
        match sync_counts(ctx, config, client, &to_count).await {
            Ok(()) => counted.extend(to_count.iter().map(|folder| folder.id)),
            Err(error) => {
                tracing::warn!(account_id, %error, "Exchange unread counts failed");
            }
        }
    }
    Ok(pass)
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
    // whole, which is why it's asked for on its own.
    known.sync_issues = match client.distinguished_folders(&[SYNC_ISSUES]).await {
        Ok(answers) => answers.into_iter().next().and_then(|answer| answer.ok()),
        Err(CoreError::Exchange(_)) => None,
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
    sync_folders(ctx, config, client, &known).await
}

/// Reads the folder tree's changes, or the whole tree the first time, and
/// makes the account's folders those it places.
async fn sync_folders(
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
    if !whole && changed.is_empty() && deleted.is_empty() {
        if state != saved {
            ctx.db
                .write(move |conn| repo::ews::set_folder_state(conn, account_id, state.as_deref()))
                .await?;
        }
        return Ok(());
    }
    let known = known.clone();
    let (removed, moved) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::ews::change_tree(&tx, account_id, &changed, &deleted, whole)?;
            let tree = repo::ews::tree(&tx, account_id)?;
            let placed = placed_folders(&tree, &known);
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
    Ok(())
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
    let mut archive_found = false;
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
                && ["archive", "archives"]
                    .iter()
                    .any(|name| folder.name.eq_ignore_ascii_case(name))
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
    /// It's up to date.
    current: bool,
    /// Its mail changed on the server, or here, so its unread count may
    /// have. Changes to mail before the account's history count too.
    changed: bool,
}

/// Reads the changes of `folder` since its state, or lists all of it,
/// downloading the mail received within the account's mail history. A
/// listing that downloaded less than the history now asks for starts again,
/// as does one whose state the server no longer takes, and one that runs
/// while the history is shorter keeps that its later pages skip more.
/// `places` has the account's folders by their ids on the server.
async fn sync_items(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
    places: &HashMap<String, (i64, Option<String>)>,
    mut folder: SyncedFolder,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<FolderRead> {
    let mut read = FolderRead::default();
    let widened = match (folder.history_from, cutoff) {
        (Some(from), Some(cutoff)) => cutoff < from,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if widened || (folder.item_state.is_none() && !folder.listing) {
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
    let mut relisted = false;
    for _ in 0..PAGES_PER_PASS {
        let page = match client
            .item_changes(&folder.ews_id, folder.item_state.as_deref())
            .await?
        {
            Ok(page) => page,
            Err(problem) if problem.code() == INVALID_SYNC_STATE && !relisted => {
                relisted = true;
                begin_listing(ctx, &mut folder, cutoff).await?;
                continue;
            }
            // Gone since the tree was read, which the next pass finds.
            Err(problem) if matches!(problem.code(), SYNC_FOLDER_NOT_FOUND | FOLDER_NOT_FOUND) => {
                tracing::info!(account_id = config.id, folder = %folder.path, "Exchange folder is gone");
                return Ok(read);
            }
            Err(problem) => return Err(client.error(problem)),
        };
        apply_page(
            ctx, config, client, places, &folder, &page, cutoff, live_since,
        )
        .await?;
        read.changed |= !page.changes.is_empty();
        folder.item_state = Some(page.state);
        if page.last {
            if folder.listing {
                let folder_id = folder.id;
                let removed = ctx
                    .db
                    .write(move |conn| repo::ews::finish_listing(conn, folder_id))
                    .await?;
                read.changed |= !removed.thread_ids.is_empty();
                publish(ctx, removed.thread_ids, removed.paths).await;
            }
            read.current = true;
            return Ok(read);
        }
    }
    read.more = true;
    Ok(read)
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

/// Applies a page of changes to `folder`'s mail and keeps the page's state
/// with them.
#[allow(clippy::too_many_arguments)]
async fn apply_page(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
    places: &HashMap<String, (i64, Option<String>)>,
    folder: &SyncedFolder,
    page: &ItemPage,
    cutoff: Option<i64>,
    live_since: i64,
) -> Result<()> {
    let account_id = config.id;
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
    let items = read_items(client, &wanted).await?;
    let changes = page.changes.clone();
    let state = page.state.clone();
    let folder = folder.clone();
    let places = places.clone();
    let live = !folder.listing;
    let (thread_ids, notified, paths, waiting) =
        ctx.db
            .write(move |conn| {
                let tx = conn.transaction()?;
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
                                let Some((target, _)) = place else {
                                    // In a folder this device doesn't keep.
                                    removed.extend(repo::ews::forget(&tx, kept.id)?);
                                    continue;
                                };
                                // A message changed on the server, as a draft
                                // edited on another device, comes again whole,
                                // unless work queued on it waits.
                                if !content_changed(&kept, item)
                                    || repo::actions::has_pending_for_message(&tx, kept.id)?
                                {
                                    let kept_changed = repo::ews::keep_message(
                                        &tx,
                                        &kept,
                                        *target,
                                        item.is_read,
                                        item.flagged(),
                                    )?;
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
                            let Some((target, role)) =
                                place.filter(|(target, _)| *target == folder.id)
                            else {
                                continue;
                            };
                            // The copy in Drafts of a draft sent from here,
                            // which goes.
                            if repo::ews::deletion_queued(&tx, account_id, &id)? {
                                continue;
                            }
                            let headers = item.headers();
                            // The copy the server filed of mail sent from here
                            // is that mail, found by its Message-ID.
                            if role.as_deref() == Some(roles::SENT)
                                && let Some(original) = headers.message_id.as_deref().map_or(
                                    Ok(None),
                                    |message_id| {
                                        repo::ews::sent_original(
                                            &tx, account_id, folder.id, message_id,
                                        )
                                    },
                                )?
                            {
                                repo::ews::set_message_id(&tx, original, &id)?;
                                if let Some(kept) = repo::ews::message(&tx, account_id, &id)? {
                                    repo::ews::keep_message(
                                        &tx,
                                        &kept,
                                        *target,
                                        item.is_read,
                                        item.flagged(),
                                    )?;
                                    touched.extend(kept.thread_id);
                                }
                                continue;
                            }
                            let imported = importer.insert(
                                &tx,
                                &headers,
                                &Delivery {
                                    folder_id: *target,
                                    folder_role: role.as_deref(),
                                    uid: None,
                                    received_ms: item.received_ms,
                                    seen: item.is_read,
                                    flagged: item.flagged(),
                                    draft: item.is_draft,
                                    has_attachments: item.has_attachments,
                                    size: item.size,
                                    // Answered by another client, the receipt
                                    // isn't asked about here.
                                    receipt_handled: item.receipt_answered(),
                                },
                            )?;
                            repo::ews::set_message_id(&tx, imported.message_id, &id)?;
                            repo::threads::recompute(&tx, imported.thread_id)?;
                            repo::search::index_message(&tx, imported.message_id)?;
                            // Mail from a blocked sender goes to Spam as it
                            // arrives, silently.
                            if crate::turn_away(&tx, imported.message_id)? {
                                continue;
                            }
                            // Then rules sort it. What they file away or mark
                            // read stays silent.
                            let sorted = match &sorter {
                                Some(sorter) => sorter.arrived(
                                    &tx,
                                    imported.message_id,
                                    crate::rules::Arrival {
                                        headers: item.transport_headers.as_deref().map(|block| {
                                            crate::mime::header_fields(block.as_bytes())
                                        }),
                                        text: None,
                                        // The server says whether it has files.
                                        attachments_known: true,
                                    },
                                )?,
                                None => Default::default(),
                            };
                            if !sorted.unwanted {
                                importer.learn_contacts(&tx, &headers, &imported)?;
                            }
                            // Mail the server received after this worker
                            // started, in the Inbox, is new; what a sync catches
                            // up on isn't.
                            let arrived = live
                                && role.as_deref() == Some(roles::INBOX)
                                && item.received_ms.is_some_and(|at| at >= live_since);
                            if sorted.waiting {
                                importer.hold(&tx, &imported, arrived)?;
                                waiting.push(imported.message_id);
                            } else {
                                importer.announce(&tx, &imported, arrived && !sorted.silent())?;
                            }
                        }
                        ItemChange::Deleted { id } => {
                            // Only what the server deleted where it had it: a
                            // message that moved keeping its id is in another
                            // folder now.
                            if let Some(kept) = repo::ews::message(&tx, account_id, &id)?
                                && repo::ews::server_folder(&tx, &kept)? == Some(folder.id)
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
                repo::ews::set_item_state(&tx, folder.id, &state)?;
                tx.commit()?;
                Ok((thread_ids, notified, removed.paths, waiting))
            })
            .await?;
    publish(ctx, thread_ids, paths).await;
    if !notified.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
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
    client: &Client,
    waiting: Vec<i64>,
) -> Result<()> {
    for message_id in waiting {
        match fetch_body(ctx, config, client, message_id, false).await {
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

/// Whether a message kept here changed on the server since: its subject
/// differs, or it's a draft whose size does, as one edited on another device.
fn content_changed(kept: &KeptMessage, item: &crate::exchange::mail::Item) -> bool {
    kept.subject != item.headers().subject || (kept.is_draft && kept.size != item.size)
}

/// The properties of the items `wanted`, by their ids. Items gone since, or
/// whose properties can't be read, are left out.
async fn read_items(
    client: &Client,
    wanted: &[(String, ItemKind)],
) -> Result<HashMap<String, crate::exchange::mail::Item>> {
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
    client: &Client,
    folders: &[SyncedFolder],
) -> Result<()> {
    let mut counts = Vec::new();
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
    Ok(())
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

/// Downloads the next body that waits to come ahead of time (#253), when
/// the account's settings want bodies and the connection isn't metered.
/// Returns whether more may wait.
async fn download_ahead(ctx: &SyncCtx, config: &AccountConfig, client: &Client) -> Result<bool> {
    if config.settings.download == DownloadPolicy::Headers || ctx.metered.downloads_wait() {
        return Ok(false);
    }
    let account_id = config.id;
    let since = config.settings.mail_history.cutoff_ms_at(now_ms());
    let unsynced = config.settings.unsynced_folders.clone();
    let queued = ctx
        .db
        .read(move |conn| {
            let left_out = repo::folders::left_out(conn, account_id, &unsynced)?
                .into_iter()
                .map(|folder| folder.id)
                .collect::<Vec<_>>();
            repo::ews::body_download_queue(conn, account_id, since, LARGEST_AHEAD, 1, &left_out)
        })
        .await?;
    let Some(next) = queued.into_iter().next() else {
        return Ok(false);
    };
    let _memory = reserve_background_body_bytes(next.size.max(0) as u64).await;
    match fetch_body(ctx, config, client, next.message_id, false).await {
        Ok(thread_ids) => {
            if !thread_ids.is_empty() {
                ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
            }
            Ok(true)
        }
        // Something about this message: it waits as a body that failed does,
        // and comes when it's opened.
        Err(error) if about_the_message(&error) => {
            tracing::warn!(account_id, message_id = next.message_id, %error, "Exchange: a body didn't download");
            record_content_failure_details(ctx, vec![(next.message_id, error.to_string())]).await?;
            Ok(true)
        }
        Err(error) => Err(error),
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
pub(crate) async fn download(client: &Client, ews_id: &str, size: Option<i64>) -> Result<Vec<u8>> {
    let too_large = || CoreError::ResponseTooLarge {
        context: "Exchange message",
        max_bytes: MAX_MESSAGE_BYTES,
    };
    if size.is_some_and(|size| usize::try_from(size).map_or(true, |size| size > MAX_MESSAGE_BYTES))
    {
        return Err(too_large());
    }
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

/// Downloads a message whole and stores it, as when it's opened, unless
/// it's here already and not `again`, as when its file went, and goes on
/// with the rules that waited for it. Returns the threads that show it.
async fn fetch_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Client,
    message_id: i64,
    again: bool,
) -> Result<Vec<i64>> {
    let account_id = config.id;
    let message = remote(ctx, account_id, message_id).await?;
    if message.cached && !again {
        return Ok(Vec::new());
    }
    let raw = download(client, &message.ews_id, message.size).await?;
    // Parsing a large message takes a while.
    let (parsed, raw) = tokio::task::spawn_blocking(move || (ingest::parse_or_text(&raw), raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?;
    let calendar_events = ingest::calendar_parts(&parsed);
    let dir = ctx.paths.mail_dir(account_id);
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(format!("{message_id}.ews.eml"));
    crate::file_io::write_atomic(&path, &raw, "Exchange message cache").await?;
    drop(raw);
    let path_string = path.to_string_lossy().into_owned();
    let ews_id = message.ews_id;
    let stored = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // The message may have gone, or come again, while it downloaded.
            let current = tx
                .query_row(
                    "SELECT thread_id FROM messages WHERE id = ?1 AND ews_id = ?2",
                    params![message_id, ews_id],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?;
            let Some(thread_id) = current else {
                return Ok(None);
            };
            let mut thread_ids = ingest::store_body(&tx, message_id, &path_string, &parsed)?;
            // Rules that waited for this body go on (#238).
            let fresh = crate::rules::resume(&tx, message_id)?
                .filter(|resumed| resumed.announced)
                .map(|resumed| resumed.thread_id);
            if let Some(thread_id) = thread_id {
                repo::threads::recompute(&tx, thread_id)?;
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            tx.commit()?;
            Ok(Some((thread_ids, fresh)))
        })
        .await?;
    let Some((thread_ids, fresh)) = stored else {
        let _ = tokio::fs::remove_file(path).await;
        return Ok(Vec::new());
    };
    if let Some(thread_id) = fresh {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: vec![thread_id],
        });
    }
    // The message shows without its invitation's card if this fails.
    if let Err(error) = ingest::store_calendar_events(
        ctx,
        account_id,
        vec![(message_id, calendar_events)],
        ingest::Arrival::Received,
    )
    .await
    {
        tracing::warn!(account_id, message_id, %error, "could not record an Exchange message's invitations");
    }
    Ok(thread_ids)
}

/// The body worker's client, made when first needed.
async fn body_client<'a>(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &'a mut Option<Client>,
) -> Result<&'a Client> {
    if client.is_none() {
        *client = Some(connect(ctx, config).await?);
    }
    Ok(client.as_ref().expect("the client was made above"))
}

/// Whether an error is about one message, which leaves the connection as
/// it was.
fn about_the_message(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::NotFound(_) | CoreError::Mime(_) | CoreError::ResponseTooLarge { .. }
    )
}

/// Opens messages and their attachments with a client of its own, so they
/// never wait behind a sync.
async fn body_actor(ctx: SyncCtx, config: AccountConfig, mut rx: mpsc::Receiver<PriorityFetchCmd>) {
    let mut client = None;
    while let Some(command) = rx.recv().await {
        match command {
            PriorityFetchCmd::Body(message_id) => {
                let fetched = async {
                    let connected = body_client(&ctx, &config, &mut client).await?;
                    fetch_body(&ctx, &config, connected, message_id, false).await
                }
                .await;
                match fetched {
                    Ok(thread_ids) => {
                        if !thread_ids.is_empty() {
                            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
                        }
                    }
                    Err(error) => {
                        if !about_the_message(&error) {
                            client = None;
                        }
                        tracing::warn!(account_id = config.id, message_id, %error, "Exchange body fetch failed");
                        let _ = ctx
                            .db
                            .write(move |conn| {
                                repo::messages::set_body_state(conn, message_id, "none")
                            })
                            .await;
                    }
                }
            }
            PriorityFetchCmd::Attachment {
                attachment_id,
                complete,
            } => {
                let result = fetch_attachment(&ctx, &config, &mut client, attachment_id)
                    .await
                    .map_err(|error| {
                        if !about_the_message(&error) {
                            client = None;
                        }
                        error.to_string()
                    });
                let _ = complete.send(result);
            }
            // Exchange accounts aren't searched on their servers yet, which
            // the app knows (see `search_server`).
            PriorityFetchCmd::Search { complete, .. } => {
                let _ = complete.send(Err(
                    "Flectar Mail doesn't search Exchange servers yet".into()
                ));
            }
        }
    }
}

/// An attachment, read from its message's stored file, which downloads
/// first when it isn't here.
async fn fetch_attachment(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &mut Option<Client>,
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
            fetch_body(ctx, config, connected, message_id, true).await?;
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
