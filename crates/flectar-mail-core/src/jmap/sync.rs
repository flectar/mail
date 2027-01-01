//! Durable JMAP Mail synchronization and submission actor.

use crate::archive_by_date;
use crate::caldav::task::MailSession;
use crate::db::BulkWrites;
use crate::db::repo;
use crate::db::repo::folders::FolderPermissions;
use crate::db::repo::messages::NewMessage;
use crate::error::{CoreError, LimitKind, Result};
use crate::events::CoreEvent;
use crate::jmap::client::{self, ConnectedClient};
use crate::jmap::held::Standing;
use crate::jmap::methods;
use crate::jmap::refused::{self, Refusals};
use crate::jmap::shares::{self, Span};
use crate::models::{
    AccountConfig, Address, DownloadPolicy, Importance, MailProtocol, MailRights,
    SenderDeliveryStatus, ServerRulesState, ServerSearchCursor, now_ms, roles,
};
use crate::open_drafts::OpenDrafts;
use crate::queue::{batch::in_parts, note_each};
use crate::sync::body_failures::{self, BodyFailure};
use crate::sync::engine::{
    BodyFetch, FolderChecks, PauseEnd, PriorityFetchCmd, SERVER_SEARCH_PAGES, ServerHits, SyncCmd,
    SyncCtx, begin_pass, caught_up, check_interval, current_settings, note_limit, set_state,
    set_state_error, showing_checks, store_end, stored_sync_interval, tell_caught_up, tell_state,
    wait_for_turn, wait_out_pause,
};
use crate::sync::pacing;
use crate::waiting::large_step;
use futures::FutureExt;
use jmap_client::core::changes::ChangesResponse;
use jmap_client::core::error::{MethodError, MethodErrorType};
use jmap_client::core::query::QueryResponse;
use jmap_client::core::request::Request;
use jmap_client::core::response::{
    EmailGetResponse, EmailSetResponse, EmailSubmissionSetResponse, IdentityGetResponse,
    MailboxGetResponse,
};
use jmap_client::core::set::{SetErrorType, SetObject};
use jmap_client::email::import::EmailImportResponse;
use jmap_client::email::{BodyProperty, Email, Header, HeaderValue, Property as EmailProperty};
use jmap_client::mailbox::{Mailbox, Property as MailboxProperty, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

mod changes;
mod drafts;
mod sends;
use drafts::NewVersion;
use sends::Page;
pub(crate) use sends::Sends;

pub(super) const PAGE: usize = 500;
const MAX_QUERY_RESTARTS: usize = 3;
const MAX_CHANGE_PAGES: usize = 10_000;
/// How often a purge reads a batch of mail again that changed before the
/// server deleted it.
const MAX_PURGE_TRIES: usize = 5;
/// How often the server turns a change down before it counts as not allowed
/// (see [`CoreError::JmapRefused`]).
const MAX_REFUSALS: i64 = 3;
const MAX_JMAP_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
/// Stalwart reads a message in full to list its attachments, so one listing
/// request covers at most this many message bytes, or a single larger
/// message. A request the server doesn't answer in time lowers it.
const ATTACHMENT_LISTING_BYTES: i64 = 32 * 1024 * 1024;
const ATTACHMENT_LISTING_EMAILS: usize = 50;
/// Downloading a body ahead of time costs the server the same read, so one
/// body download is bounded alike (#253).
const BODY_DOWNLOAD_BYTES: i64 = ATTACHMENT_LISTING_BYTES;
const BODY_DOWNLOAD_EMAILS: usize = ATTACHMENT_LISTING_EMAILS;
/// The most text of one body part a body download asks for. A message with a
/// longer one downloads whole, as when it's opened.
const MAX_BODY_VALUE_BYTES: usize = 1024 * 1024;
/// The header fields a body downloaded ahead of time reads, as the whole
/// message would give them: whether its sender is verified, how to
/// unsubscribe, and where the list takes mail.
const BODY_HEADERS: [&str; 6] = [
    "From",
    "Authentication-Results",
    "List-Unsubscribe",
    "List-Unsubscribe-Post",
    "List-Id",
    "List-Post",
];

/// `folder_checks` holds the folders left out of the account's sync that
/// were opened, which its next pass checks (#253). `contacts_rx` brings
/// requests to sync the account's contacts now, each answered once a sync
/// that started after it finished. `send_rx` tells of new sends.
pub(crate) fn spawn(
    ctx: SyncCtx,
    config: AccountConfig,
    rx: mpsc::Receiver<SyncCmd>,
    body_rx: mpsc::Receiver<PriorityFetchCmd>,
    settings_rx: watch::Receiver<crate::models::AccountSettings>,
    folder_checks: FolderChecks,
    (contacts_rx, send_rx): (mpsc::Receiver<oneshot::Sender<()>>, mpsc::Receiver<()>),
) -> Vec<tokio::task::JoinHandle<()>> {
    debug_assert_eq!(config.mail_protocol, MailProtocol::Jmap);
    let contacts = ContactRequests {
        rx: contacts_rx,
        waiting: Vec::new(),
    };
    vec![
        crate::net::timeouts::spawn_with(|| {
            showing_checks(
                ctx.clone(),
                config.id,
                actor(
                    ctx.clone(),
                    config.clone(),
                    rx,
                    settings_rx,
                    folder_checks,
                    (contacts, send_rx),
                ),
            )
        }),
        crate::net::timeouts::spawn_with(|| body_actor(ctx, config, body_rx)),
    ]
}

/// Requests to sync the account's contacts now, and those waiting for a
/// sync that started after theirs.
struct ContactRequests {
    rx: mpsc::Receiver<oneshot::Sender<()>>,
    waiting: Vec<oneshot::Sender<()>>,
}

impl ContactRequests {
    /// Tells those waiting that contacts synced, or couldn't.
    fn answer(&mut self) {
        for waiter in self.waiting.drain(..) {
            let _ = waiter.send(());
        }
    }
}

const IDENTITY_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How long a worker goes on with a Session before reading it again, though
/// no response named another state. RFC 8620 section 2 has the state change
/// whenever anything in the Session does, but Apache James keeps it as it
/// delegates accounts, which would otherwise wait for the next connection.
const SESSION_REREAD_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How long passes without news leave the account's calendar connection
/// alone.
const CALENDARS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Reads the account's automatic replies back, so that replies set in
/// webmail show in the app too.
pub(crate) async fn sync_auto_reply(
    ctx: &SyncCtx,
    account_id: i64,
    connected: &ConnectedClient,
) -> Result<()> {
    let saved_at = ctx
        .db
        .read(move |conn| repo::auto_replies::saved_at(conn, account_id))
        .await?;
    let reply = match crate::jmap::sieve::replies(connected) {
        Some(mut scripts) => crate::sieve::read_from(&mut scripts).await?,
        None => crate::jmap::vacation::read(connected).await?,
    };
    let changed = ctx
        .db
        .write(move |conn| {
            let read = repo::auto_replies::Origin::Read { saved_at };
            repo::auto_replies::store(conn, account_id, &reply, now_ms(), read)
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::AutoReplyChanged { account_id });
    }
    Ok(())
}

/// Puts the account's rules on its server, when it runs Sieve scripts.
async fn sync_server_rules(ctx: &SyncCtx, account_id: i64, connected: &ConnectedClient) {
    let writer = crate::server_rules::writer(account_id);
    let _writing = writer.lock().await;
    let state = match crate::jmap::sieve::scripts(connected) {
        Some(mut scripts) => {
            match crate::server_rules::mirror(ctx, account_id, &mut scripts, None).await {
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(account_id, %error, "JMAP rules on the server failed");
                    ServerRulesState::Failed(error.to_string())
                }
            }
        }
        None => ServerRulesState::Unavailable,
    };
    if let Err(error) = crate::server_rules::store_state(ctx, account_id, state).await {
        tracing::warn!(account_id, %error, "JMAP rules on the server unrecorded");
    }
}

async fn sync_sender_identities(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<()> {
    let identities = crate::sender_identities::jmap_sender_identities(config, c).await?;
    let account_id = config.id;
    ctx.db
        .write(move |conn| repo::sender_identities::replace(conn, account_id, &identities))
        .await
}

async fn connect(ctx: &SyncCtx, config: &AccountConfig) -> Result<ConnectedClient> {
    client::connect_signed_in(&ctx.db, &ctx.credentials, config).await
}

async fn actor(
    ctx: SyncCtx,
    mut config: AccountConfig,
    mut rx: mpsc::Receiver<SyncCmd>,
    mut settings: watch::Receiver<crate::models::AccountSettings>,
    folder_checks: FolderChecks,
    (mut contacts, mut send_rx): (ContactRequests, mpsc::Receiver<()>),
) {
    let mut waiters = Vec::new();
    // Waits after failures other than the server asking to wait. Those the
    // account's pace keeps.
    let mut retry = pacing::Retry::default();
    let mut kept = Kept::default();
    // Contacts sync in idle time, after a pass that may have missed changes
    // to them, or when a push of them or a request asks. A sync that failed
    // tries again after the next pass.
    let mut contacts_due = true;
    let mut contacts_failed = false;
    // Mail that came in before this worker started is caught up on silently.
    let live_since = crate::sync::ingest::live_since(now_ms());
    let mut listing_bytes = ATTACHMENT_LISTING_BYTES;
    let mut body_bytes = BODY_DOWNLOAD_BYTES;
    // Kept from one sync to the next, with its connection. A failed sync or a
    // changed Session makes the next one connect again.
    let mut session: Option<Arc<ConnectedClient>> = None;
    // Pushes come over the one connection of the account's sign-in, which
    // its worker and those of its shared mailboxes share, while the account
    // uses push. The worker takes those of the accounts it follows.
    let mut listener: Option<super::push::Listener> = None;
    let mut interest = Interest {
        mail: config.jmap_account_id.clone(),
        ..Interest::default()
    };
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
                SyncCmd::SyncNow { complete } => {
                    waiters.extend(complete);
                    contacts_due = true;
                }
                SyncCmd::NetworkBack => {
                    // A connection from before may be dead.
                    session = None;
                    contacts_due = true;
                }
                _ => {}
            }
        }
        // Before the settings are read, so a change that comes later needs
        // another sync for agents.
        let started = now_ms();
        let account_id = config.id;
        let (stored, start) = match &session {
            Some(_) => {
                begin_pass(&ctx, account_id, &mut settings, move |conn| {
                    Start::read(conn, account_id)
                })
                .await
            }
            // An account that isn't connected shows that until it is.
            None => (
                current_settings(&ctx, account_id, &mut settings).await,
                None,
            ),
        };
        config.settings = stored;
        if !pacing::push(&config.settings) {
            listener = None;
        } else if listener.is_none() {
            match crate::sync::engine::token_owner(&ctx.db, &config).await {
                Ok(owner) => listener = Some(ctx.push_hubs.listen(&ctx, owner)),
                Err(error) => {
                    tracing::debug!(account_id = config.id, %error, "JMAP push has no sign-in to listen with; checking at intervals");
                }
            }
        }
        // Pushes heard from now on are of changes this pass may not see.
        let pass_started = Instant::now();
        // A shared mailbox's Session is its owner's, which that account's
        // worker reads again.
        let reused = if config.is_shared_mailbox() {
            session
                .take()
                .filter(|connected| !connected.session_changed())
        } else {
            session_to_reuse(
                config.id,
                session.take(),
                &mut kept.session_read_at,
                std::time::Instant::now(),
            )
            .await
        };
        let outcome = large_step(sync_pass(
            &ctx,
            &config,
            reused,
            start,
            &mut kept,
            &mut send_rx,
            &folder_checks,
            live_since,
            started,
        ))
        .await;
        // The next check as the account's settings say, varied a little so
        // accounts don't check together; none when it checks only when asked.
        let at_rest = outcome.as_ref().ok().and_then(|(_, end)| end.at_rest);
        let interval = match at_rest {
            Some(app) => pacing::check_interval(&config.settings, app),
            None => check_interval(&ctx.db, &config.settings).await,
        };
        let refused = matches!(outcome, Err(CoreError::Auth(_) | CoreError::NeedsReauth));
        let (connected, delay) = match outcome {
            Ok((connected, end)) => {
                retry.reset();
                ctx.pace.account(config.id).reached();
                if let Ok(owner) = crate::sync::engine::token_owner(&ctx.db, &config).await {
                    ctx.push_hubs.reached(owner);
                }
                if end.more {
                    // The rest of a long queue goes on in passes of its own
                    // at once. Without push, nothing else would start them
                    // before the next check.
                    ctx.bus.emit(CoreEvent::NetworkState { online: true });
                    finish_waiters(&mut waiters, Ok(()));
                    session = Some(connected);
                    continue;
                }
                if at_rest.is_none() {
                    set_state(&ctx, config.id, "idle").await;
                }
                ctx.bus.emit(CoreEvent::NetworkState { online: true });
                finish_waiters(&mut waiters, Ok(()));
                let signed_in = MailSession::Jmap(connected.clone());
                ctx.calendars.mail_checked(config.id, signed_in).await;
                (Some(connected), interval.map(pacing::varied))
            }
            Err(error @ (CoreError::Auth(_) | CoreError::NeedsReauth)) => {
                // A shared mailbox says why: the account it opens with was
                // refused, or the server no longer shares it.
                if config.is_shared_mailbox() {
                    let message = crate::shared_mailboxes::sync_failure(&config, &error);
                    set_state_error(&ctx, config.id, "needs_reauth", &message).await;
                } else {
                    set_state(&ctx, config.id, "needs_reauth").await;
                }
                finish_waiters(&mut waiters, Err(error.to_string()));
                // Contacts can't sync without a connection either.
                contacts.answer();
                (None, interval.map(pacing::varied))
            }
            Err(error @ CoreError::RateLimited { .. }) => {
                // The wait at the top answers the checks waiting for this one.
                tracing::warn!(account_id = config.id, %error, "JMAP: the server asked to wait");
                note_limit(&ctx, config.id, &error);
                continue;
            }
            Err(error) => {
                let message = error.to_string();
                set_state_error(&ctx, config.id, "offline", &message).await;
                ctx.bus.emit(CoreEvent::NetworkState { online: false });
                finish_waiters(&mut waiters, Err(message));
                contacts.answer();
                // Never later than the next check would be.
                let due = retry.failed(&error);
                let wait = due.saturating_duration_since(Instant::now());
                (
                    None,
                    Some(interval.map_or(wait, |interval| interval.min(wait))),
                )
            }
        };
        let deadline = tokio::time::sleep(delay.unwrap_or(std::time::Duration::MAX));
        tokio::pin!(deadline);
        if let Some(connected) = &connected {
            interest = Interest::of(&ctx, config.id, connected).await;
        }
        let mut downloading = connected.is_some() && !kept.all_downloaded;
        let mut listing = downloading;
        // Held from the first full batch of texts until none is left or
        // something else wants the worker.
        let mut bulk_writes = None;
        // The network came back, so the connection may be dead.
        let mut fresh = false;
        loop {
            // Contacts, body downloads and attachment listing fill idle time
            // and give way as soon as anything else needs the actor: contacts
            // with a whole sync, which takes one request unless much changed,
            // and the others one request at a time. Bodies go before
            // attachments, as each of their requests lists the attachments
            // too.
            let idle_work = contacts_due || downloading || listing;
            let wake = next_wake(
                &mut rx,
                &mut contacts,
                &mut settings,
                &mut waiters,
                Pushes {
                    listener: listener.as_mut(),
                    interest: &interest,
                    since: pass_started,
                },
                deadline.as_mut(),
                &ctx.calendars,
                config.id,
            );
            let wake = match &connected {
                Some(connected) if idle_work => match wake.now_or_never() {
                    Some(wake) => wake,
                    None => {
                        let step = async {
                            if contacts_due {
                                contacts_due = false;
                                contacts_failed =
                                    !large_step(super::contacts::sync(&ctx, config.id, connected))
                                        .await;
                                contacts.answer();
                            } else if downloading {
                                let download = download_bodies(
                                    &ctx,
                                    &config,
                                    connected,
                                    &mut body_bytes,
                                    &mut bulk_writes,
                                );
                                downloading = match large_step(download).await {
                                    Ok(downloaded) => downloaded,
                                    Err(error) => {
                                        tracing::warn!(account_id = config.id, %error, "JMAP body download failed; retrying after the next sync");
                                        false
                                    }
                                };
                                if !downloading {
                                    bulk_writes = None;
                                }
                            } else {
                                let list =
                                    list_attachments(&ctx, &config, connected, &mut listing_bytes);
                                listing = match large_step(list).await {
                                    Ok(listed) => listed,
                                    Err(error) => {
                                        tracing::warn!(account_id = config.id, %error, "JMAP attachment listing failed; retrying after the next sync");
                                        false
                                    }
                                };
                            }
                            Ok(())
                        };
                        let beside = sends::beside(&ctx, &config, connected, &mut send_rx, step);
                        let more = match large_step(beside).await {
                            Ok(((), sent)) => sent.leaves_work(&ctx, config.id).await,
                            Err(error) => Err(error),
                        };
                        match more {
                            Ok(false) => continue,
                            Ok(true) => break,
                            // The next pass keeps the wait the server asked
                            // for, and says so if it refuses the sign-in.
                            Err(error @ CoreError::RateLimited { .. }) => {
                                note_limit(&ctx, config.id, &error);
                                break;
                            }
                            Err(CoreError::Auth(_) | CoreError::NeedsReauth) => {
                                fresh = true;
                                break;
                            }
                            Err(error) => {
                                tracing::warn!(account_id = config.id, %error, "JMAP sends failed; retrying after the next sync");
                                continue;
                            }
                        }
                    }
                },
                _ => wake.await,
            };
            match wake {
                Wake::Shutdown => return,
                Wake::Sync { contacts } => contacts_due |= contacts || contacts_failed,
                Wake::Returned => {
                    fresh = true;
                    // An account that checks only when asked, or whose
                    // sign-in was refused, goes on waiting. Its next pass
                    // connects again.
                    if refused || (interval.is_none() && connected.is_some()) {
                        continue;
                    }
                    contacts_due = true;
                }
                // Mail is as it was. Without a connection, a pass makes one.
                Wake::Contacts => {
                    contacts_due = true;
                    if connected.is_some() {
                        continue;
                    }
                }
            }
            // After a pass that failed, what wants the next one waits a moment.
            if connected.is_none() {
                let at = retry.sooner(deadline.deadline());
                if at > Instant::now() {
                    deadline.as_mut().reset(at);
                    continue;
                }
            }
            break;
        }
        session = connected.filter(|_| !fresh);
    }
}

/// What a worker remembers from one pass to the next.
struct Kept {
    /// When the Session of its connection was last read.
    session_read_at: std::time::Instant,
    /// What the server said of its calendars in that Session.
    calendars_offered: Option<super::calendars::Offer>,
    /// When the account's calendar connection was last found to be as it
    /// says, and signed in.
    calendars_as_offered_at: Option<std::time::Instant>,
    /// The account's folders as the last pass that stored the mailboxes of
    /// this connection left them.
    folders: Option<Vec<repo::folders::Folder>>,
    /// The last pass found that no text and no list of attachments is left
    /// to download.
    all_downloaded: bool,
    /// When the senders, the automatic reply and the rules were last read.
    identities_synced_at: Option<std::time::Instant>,
    /// The last pass ended without an answer to its mail, and didn't ask for
    /// those then.
    settings_first: bool,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            session_read_at: std::time::Instant::now(),
            calendars_offered: None,
            calendars_as_offered_at: None,
            folders: None,
            all_downloaded: false,
            identities_synced_at: None,
            settings_first: false,
        }
    }
}

/// What a pass needs from the store before it asks the server anything.
struct Start {
    /// The Email state that new mail is asked for from, once the account's
    /// mail is here, unless a change of the user waits to go out, and the
    /// headers its rules test.
    since: Option<(String, Vec<String>)>,
}

impl Start {
    fn read(conn: &rusqlite::Connection, account_id: i64) -> Result<Self> {
        let state = conn
            .query_row(
                "SELECT email_state FROM jmap_sync_state
                 WHERE account_id = ?1 AND full_sync_state IS NULL
                   AND mailbox_state IS NOT NULL",
                [account_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let since = match state {
            Some(state) if !repo::actions::has_due(conn, account_id, now_ms())? => {
                Some((state, crate::rules::header_names(conn, account_id)?))
            }
            _ => None,
        };
        Ok(Self { since })
    }
}

/// How a pass ended.
#[derive(Default)]
struct PassEnd {
    /// Another pass goes on at once.
    more: bool,
    /// The app's interval between checks, of a pass that already brought the
    /// account to rest.
    at_rest: Option<std::time::Duration>,
}

/// One pass over `reused`, or a new connection without one. `start` is what
/// was read for the first, as the account's check began. Returns the
/// connection and how the pass ended.
#[allow(clippy::too_many_arguments)]
async fn sync_pass(
    ctx: &SyncCtx,
    config: &AccountConfig,
    reused: Option<Arc<ConnectedClient>>,
    start: Option<Start>,
    kept: &mut Kept,
    send_rx: &mut mpsc::Receiver<()>,
    folder_checks: &FolderChecks,
    live_since: i64,
    started: i64,
) -> Result<(Arc<ConnectedClient>, PassEnd)> {
    let connects = reused.is_none();
    let connected = match reused {
        Some(connected) => connected,
        None => {
            let connected = Arc::new(connect(ctx, config).await?);
            kept.session_read_at = std::time::Instant::now();
            persist_session(ctx, config.id, &connected).await?;
            kept.calendars_offered = None;
            kept.folders = None;
            connected
        }
    };
    // With mail here already and nothing that waits to go out, new mail is
    // asked for before anything that it doesn't need.
    let settings_first = std::mem::take(&mut kept.settings_first);
    kept.all_downloaded = false;
    // A new connection may have found another account.
    let start = start.filter(|_| !connects);
    let begun = start.is_some();
    let account_id = config.id;
    let Start { since } = match start {
        Some(start) => start,
        None => {
            let read = move |conn: &mut rusqlite::Connection| Start::read(conn, account_id);
            ctx.db.read(read).await?
        }
    };
    let mail_first = since.is_some() && !settings_first;
    if !mail_first {
        read_settings(ctx, config, &connected, kept, connects).await;
    }
    // The account is at rest once what is read after its mail is here.
    let settings_follow = mail_first && settings_due(kept, connects);
    let mail = async {
        if !begun {
            set_state(ctx, config.id, "syncing").await;
        }
        // Before any send, which would make the mailboxes for drafts and
        // sent mail if they weren't known yet.
        let news = match since {
            Some((since, headers)) => {
                ask_for_news(ctx, config.id, &connected, since, headers).await?
            }
            None => None,
        };
        let news = match news {
            Some((mailboxes, news)) => {
                let quiet = nothing_new(
                    ctx,
                    config,
                    &connected,
                    kept,
                    folder_checks,
                    (&mailboxes.0, &news),
                    started,
                    !settings_follow,
                );
                if let Some(end) = quiet.await? {
                    return Ok(end);
                }
                let mailboxes = every_mailbox(&connected, mailboxes).await?;
                let folders = store_mailboxes(ctx, config.id, &connected, mailboxes).await?;
                kept.folders = Some(folders);
                Some(news)
            }
            None => {
                sync_mailboxes(ctx, config.id, &connected).await?;
                None
            }
        };
        let mail = sync_mail(
            ctx,
            config,
            &connected,
            live_since,
            folder_checks,
            started,
            news,
        );
        let (changes_remaining, sent) =
            sends::beside(ctx, config, &connected, send_rx, mail).await?;
        // Nothing is sent from here on, as what follows looks after what
        // the server holds to send later.
        let actions_remaining = sent.leaves_work(ctx, config.id).await? || changes_remaining;
        // Scheduled mail the server holds: released, cancelled
        // elsewhere, or new from another device. Never fails a sync.
        if connected.supports_submission
            && let Err(error) = super::held::reconcile(ctx, config, &connected).await
        {
            tracing::warn!(account_id = config.id, %error, "JMAP held sends could not be followed");
        }
        // The mail came in already, so this never fails a sync. The next
        // pass goes on from the same changes.
        if let Err(error) = follow_mailbox_changes(ctx, config, &connected).await {
            tracing::warn!(account_id = config.id, %error, "JMAP mailbox changes could not be followed");
        }
        // Calendars the server offers sync in the account's calendar
        // task, and those of a CalDAV server on its site in their place.
        let known = &mut kept.calendars_offered;
        kept.calendars_as_offered_at =
            super::calendars::offer(ctx, config.id, &connected, known)
                .await
                .then(std::time::Instant::now);
        Ok::<_, CoreError>(PassEnd {
            more: actions_remaining,
            at_rest: None,
        })
    }
    .await;
    // A server that can't be reached, asked to wait or refused the sign-in
    // isn't asked for more now, but before the mail of the next pass.
    let unanswered = matches!(
        &mail,
        Err(CoreError::Offline
            | CoreError::Network(_)
            | CoreError::RateLimited { .. }
            | CoreError::NeedsReauth
            | CoreError::Auth(_))
    );
    if mail_first && unanswered {
        kept.settings_first = true;
    } else if mail_first {
        read_settings(ctx, config, &connected, kept, connects).await;
    }
    Ok((connected, mail?))
}

fn identities_due(kept: &Kept) -> bool {
    kept.identities_synced_at
        .is_none_or(|at| at.elapsed() >= IDENTITY_REFRESH_INTERVAL)
}

/// Whether [`read_settings`] has something to do.
fn settings_due(kept: &Kept, connects: bool) -> bool {
    connects || identities_due(kept)
}

/// Reads what an account has besides its mail: once `connects` made a new
/// connection, the mail accounts shared with it, and from time to time its
/// senders, automatic reply and rules. None of it fails a sync.
async fn read_settings(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: &ConnectedClient,
    kept: &mut Kept,
    connects: bool,
) {
    // What the server shares with the account comes with each Session, and its
    // shared mailboxes follow it. A shared mailbox's own Session is its
    // owner's.
    if connects && config.opens_shared_mailboxes() {
        ctx.bus.emit(CoreEvent::SharedAccountsListed(Box::new(
            crate::events::SharedAccountsListed {
                account_id: config.id,
                accounts: client::other_mail_accounts(connected).await,
            },
        )));
    }
    if !identities_due(kept) {
        return;
    }
    // A shared mailbox the user can't send from has none, and its server
    // refuses to list them.
    let identities = if connected.supports_submission {
        sync_sender_identities(ctx, config, connected).await
    } else {
        Ok(())
    };
    // Identities change rarely and only gate the From picker, so a failure
    // here must not block mail synchronization.
    match identities {
        Ok(()) => kept.identities_synced_at = Some(std::time::Instant::now()),
        Err(error) => tracing::warn!(
            account_id = config.id,
            %error,
            "JMAP identity refresh failed; keeping cached identities"
        ),
    }
    // Replies set in webmail show too. Reading them never fails a sync.
    if (crate::jmap::sieve::replies(connected).is_some()
        || crate::jmap::vacation::offered(connected))
        && let Err(error) = sync_auto_reply(ctx, config.id, connected).await
    {
        tracing::warn!(account_id = config.id, %error, "JMAP automatic replies failed");
    }
    // So do rules, nor do they fail a sync.
    sync_server_rules(ctx, config.id, connected).await;
}

/// Whether the server's answer, its Mailbox state and `news`, brings nothing
/// new and nothing waits here either. One step in the database tells, and
/// notes that the account is caught up, and with `rests` that it is at rest.
/// Otherwise the pass goes on as if this hadn't looked. The calendar connection
/// is looked after by a whole pass from time to time, as nothing here tells
/// whether it has to be.
#[allow(clippy::too_many_arguments)]
async fn nothing_new(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    kept: &mut Kept,
    folder_checks: &FolderChecks,
    (mailbox_state, news): (&str, &News),
    started: i64,
    rests: bool,
) -> Result<Option<PassEnd>> {
    use repo::messages::{jmap_attachment_listing_queue, jmap_body_download_queue};

    let account_id = config.id;
    let empty = news.emails.is_empty()
        && news.destroyed.is_empty()
        && !news.more
        && news.state == news.since;
    let calendars_kept = kept.calendars_offered.is_some()
        && !c.session_changed()
        && kept
            .calendars_as_offered_at
            .is_some_and(|at| at.elapsed() < CALENDARS_INTERVAL);
    let checks_none = folder_checks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty();
    if !empty || !calendars_kept || !checks_none || ctx.jmap_sends.left_some() {
        return Ok(None);
    }
    // They are kept again by the next pass that stores mailboxes.
    let Some(folders) = kept.folders.take() else {
        return Ok(None);
    };
    let (mailbox_state, email_state) = (mailbox_state.to_owned(), news.state.clone());
    let unsynced = config.settings.unsynced_folders.clone();
    let since = config.settings.mail_history.cutoff_ms_at(now_ms());
    let downloads =
        config.settings.download != DownloadPolicy::Headers && !ctx.metered.downloads_wait();
    let (pace, baseline) = (ctx.pace.clone(), ctx.sync_baseline.clone());
    let quiet = ctx
        .db
        .write_telling(move |conn| {
            let tx = conn.transaction()?;
            let now = now_ms();
            let same_states = tx
                .query_row(
                    "SELECT email_state IS ?2 AND mailbox_state IS ?3 AND count_state IS ?3
                            AND full_sync_state IS NULL
                     FROM jmap_sync_state WHERE account_id = ?1",
                    params![account_id, email_state, mailbox_state],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            let quiet = same_states
                && repo::folders::list(&tx, Some(account_id))? == folders
                && !folders.iter().any(|folder| catches_up(folder, &unsynced))
                && !repo::actions::has_due(&tx, account_id, now)?
                && !super::held::follows_any(&tx, account_id)?
                && crate::rules::overdue(&tx, account_id, now - crate::rules::WAIT_LIMIT_MS)?
                    .is_empty();
            if !quiet {
                return Ok((None, false));
            }
            repo::accounts::set_caught_up(&tx, account_id, started)?;
            let skip = repo::folders::left_out(&tx, account_id, &unsynced)?
                .iter()
                .map(|folder| folder.id)
                .collect::<Vec<_>>();
            let all_downloaded = (!downloads
                || jmap_body_download_queue(&tx, account_id, since, 1, &skip)?.is_empty())
                && jmap_attachment_listing_queue(&tx, account_id, 1, &skip)?.is_empty();
            let at_rest = rests.then(|| stored_sync_interval(&tx)).transpose()?;
            tx.commit()?;
            let (mut shown, mut tells) = (false, false);
            if rests {
                // First, so that no agent reads the state with the sync of
                // before.
                baseline.completed(account_id, started);
                let stored = store_end(conn, &pace, account_id, "idle", None, None)?;
                (shown, tells) = (stored.changed, stored.tells);
            }
            Ok((Some((folders, all_downloaded, at_rest, shown)), tells))
        })
        .await?;
    let Some((folders, all_downloaded, at_rest, shown)) = quiet else {
        return Ok(None);
    };
    kept.folders = Some(folders);
    kept.all_downloaded = all_downloaded;
    tell_caught_up(ctx, account_id, started);
    if shown {
        tell_state(ctx, account_id, "idle", None, None);
    }
    Ok(Some(PassEnd {
        more: false,
        at_rest,
    }))
}

/// The first changes to the account's mail since a pass before, with the
/// headers of what is new or changed.
struct News {
    /// The state they are since, and the one they lead to.
    since: String,
    state: String,
    /// There are more after them.
    more: bool,
    emails: Vec<Email>,
    destroyed: Vec<String>,
    /// The sends that had ended when they were asked for (see
    /// [`sends::Sends::so_far`]).
    asked: u64,
    /// The headers of `emails` that the account's rules test.
    rule_headers: Vec<String>,
}

/// Every mailbox the server gave, and the Mailbox state they share.
type Mailboxes = (String, Vec<Mailbox>);

/// Asks for the account's mailboxes, its changes since `since` and the
/// changed Emails in one request, whose later calls take the ids from the
/// result of an earlier one (RFC 8620 section 3.7). New mail then takes one
/// answer, and comes with the mailbox it may be the first in. None when the
/// server can't answer so. Asked for apart, each says what is wrong.
async fn ask_for_news(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    since: String,
    rule_headers: Vec<String>,
) -> Result<Option<(Mailboxes, News)>> {
    if c.asks_apart.load(Ordering::Relaxed) || c.calls_per_request() < 4 {
        return Ok(None);
    }
    let asked = ctx.jmap_sends.so_far();
    let mut request = c.request();
    ask_for_mailboxes(&mut request, c, None);
    request
        .changes_email(since.clone())
        .account_id(&c.account_id)
        // Each list of ids then fits in one Email/get.
        .max_changes(PAGE.min(max_objects_in_get(c)));
    let lists = ["/created", "/updated"].map(|list| request.last_result_reference(list));
    for list in lists {
        request
            .get_email()
            .account_id(&c.account_id)
            .ids_ref(list)
            .properties(header_properties(&rule_headers));
    }
    let answered = c.send_and_read(request, |answers| {
        let [mailboxes, changes, created, updated] = answers else {
            return Err(jmap_client::Error::Internal(format!(
                "the server answered {} of 4 calls",
                answers.len()
            )));
        };
        Ok((
            client::read_answer::<MailboxGetResponse>(mailboxes)?,
            client::read_answer::<ChangesResponse<Email>>(changes)?,
            client::read_answer::<EmailGetResponse>(created)?,
            client::read_answer::<EmailGetResponse>(updated)?,
        ))
    });
    let (mut mailboxes, mut changes, created, updated) = match answered.await {
        Ok(answered) => answered,
        Err(error) => {
            // Without a connection, asking apart gets no answer either.
            let unreached = matches!(&error, jmap_client::Error::Transport(error)
                if error.is_connect());
            // A state the server no longer knows says nothing of the next.
            let forgotten = matches!(&error, jmap_client::Error::Method(method)
                if method.p_type == MethodErrorType::CannotCalculateChanges);
            let error = client::map_error(error);
            if unreached || matches!(error, CoreError::Auth(_) | CoreError::RateLimited { .. }) {
                return Err(error);
            }
            if !forgotten {
                c.asks_apart.store(true, Ordering::Relaxed);
            }
            tracing::debug!(account_id, %error, "JMAP: asking for mailboxes and mail apart");
            return Ok(None);
        }
    };
    let mut destroyed = changes.take_destroyed();
    let mut emails = Vec::new();
    for mut page in [created, updated] {
        destroyed.extend(page.take_not_found());
        emails.extend(page.take_list());
    }
    emails.sort_by(|a, b| a.id().cmp(&b.id()));
    emails.dedup_by(|a, b| a.id() == b.id());
    let news = News {
        since,
        state: changes.new_state().to_owned(),
        more: changes.has_more_changes(),
        emails,
        destroyed,
        asked,
        rule_headers,
    };
    Ok(Some((
        (mailboxes.take_state(), mailboxes.take_list()),
        news,
    )))
}

/// The part of a pass that sends go out beside: the account's mail, the
/// folders left out in `folder_checks`, and the changes made here. Returns
/// whether to go on with more of those that are due. `news` are the first
/// changes to the mail when they were asked for already.
async fn sync_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    live_since: i64,
    folder_checks: &FolderChecks,
    started: i64,
    news: Option<News>,
) -> Result<bool> {
    sends::read_left(ctx, config, c).await?;
    sync_emails(ctx, config, c, live_since, news).await?;
    check_folders(ctx, config, c, folder_checks).await?;
    caught_up(ctx, config.id, started).await;
    crate::sync::engine::settle_waiting_rules(ctx, config.id).await;
    execute_changes(
        ctx,
        config,
        c,
        Instant::now() + crate::queue::MAX_SLICE_DURATION,
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
enum Wake {
    Shutdown,
    /// A pass, after which contacts sync too if `contacts`.
    Sync {
        contacts: bool,
    },
    /// The network came back.
    Returned,
    /// Contacts changed, or were asked for, and mail is as it was.
    Contacts,
}

/// What a worker hears of pushes: from the hub of its sign-in, if it
/// listens, the changes to what `interest` follows, and whether the
/// connection opened again after its last pass began, `since`.
struct Pushes<'a> {
    listener: Option<&'a mut super::push::Listener>,
    interest: &'a Interest,
    since: Instant,
}

/// Waits for the next reason to sync: a command, a request for contacts, a
/// settings change, the sync interval, or a push notification. A push of
/// changed calendars wakes the account's calendar task instead.
#[allow(clippy::too_many_arguments)]
async fn next_wake(
    rx: &mut mpsc::Receiver<SyncCmd>,
    contacts: &mut ContactRequests,
    settings: &mut watch::Receiver<crate::models::AccountSettings>,
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    pushes: Pushes<'_>,
    mut deadline: Pin<&mut tokio::time::Sleep>,
    calendars: &crate::caldav::task::CalTasks,
    account_id: i64,
) -> Wake {
    let Pushes {
        mut listener,
        interest,
        since,
    } = pushes;
    loop {
        let heard = async {
            match listener.as_deref_mut() {
                Some(listener) => listener.next().await,
                None => std::future::pending().await,
            }
        };
        // Checks asked for, and the interval, sync contacts as well. Queued
        // actions and settings concern mail.
        return tokio::select! {
            command = rx.recv() => match command {
                None | Some(SyncCmd::Shutdown) => Wake::Shutdown,
                Some(SyncCmd::SyncNow { complete }) => {
                    waiters.extend(complete);
                    Wake::Sync { contacts: true }
                }
                Some(SyncCmd::NetworkBack) => Wake::Returned,
                Some(_) => Wake::Sync { contacts: false },
            },
            Some(done) = contacts.rx.recv() => {
                contacts.waiting.push(done);
                Wake::Contacts
            }
            _ = settings.changed() => Wake::Sync { contacts: false },
            _ = deadline.as_mut() => Wake::Sync { contacts: true },
            heard = heard => match heard {
                Some(super::push::Heard::Changed(changes)) => {
                    let pushed = Pushed::of(&changes, interest);
                    if pushed.calendars {
                        wake_calendars(calendars, account_id);
                    }
                    match pushed.wake() {
                        Some(wake) => wake,
                        None => continue,
                    }
                }
                // Opened before the pass began, the connection told it all.
                Some(super::push::Heard::Opened { at }) if at <= since => continue,
                // Otherwise anything may have changed unheard, contacts and
                // calendars too, as when pushes came faster than the worker
                // took them.
                Some(super::push::Heard::Opened { .. }) | None => {
                    if interest.calendars.is_some() {
                        wake_calendars(calendars, account_id);
                    }
                    Wake::Sync { contacts: true }
                }
            }
        };
    }
}

/// The connection a pass goes on with: `reused`, the last pass's, unless
/// the server named another Session state since, or the Session, read again
/// once `read_at` is [`SESSION_REREAD_INTERVAL`] before `now`, changed. The
/// pass then connects again, and so takes what changed. A Session that
/// can't be read again leaves the connection to the pass, whose requests
/// show what's wrong, and is tried again after another interval.
async fn session_to_reuse(
    account_id: i64,
    reused: Option<Arc<ConnectedClient>>,
    read_at: &mut std::time::Instant,
    now: std::time::Instant,
) -> Option<Arc<ConnectedClient>> {
    let connected = reused.filter(|connected| !connected.session_changed())?;
    if now.saturating_duration_since(*read_at) < SESSION_REREAD_INTERVAL {
        return Some(connected);
    }
    match connected.session_moved().await {
        Ok(true) => return None,
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(account_id, %error, "JMAP: the Session couldn't be read again; going on with the one read before");
        }
    }
    *read_at = now;
    Some(connected)
}

/// The server accounts whose pushes a worker follows: the one its mail is
/// in, and those it keeps contacts and calendars from. Without the first, as
/// before the worker first connected, it follows the mail of all.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Interest {
    mail: Option<String>,
    contacts: Option<String>,
    calendars: Option<String>,
}

impl Interest {
    /// What the worker of `account_id` follows, connected so: of calendars,
    /// those its calendar task syncs over JMAP.
    async fn of(ctx: &SyncCtx, account_id: i64, connected: &ConnectedClient) -> Self {
        let syncs_calendars = ctx
            .calendar_db
            .read(move |conn| repo::jmap_calendars::syncs(conn, account_id))
            .await
            .unwrap_or(false);
        Self {
            mail: Some(connected.account_id.clone()),
            contacts: super::contacts::remote_account(connected),
            calendars: syncs_calendars
                .then(|| super::calendars::remote_account(connected))
                .flatten(),
        }
    }
}

/// Wakes the account's calendar task for a sync. On a task of its own, as
/// the wait that found the reason may give way to idle work before an
/// await here finished, which would lose the push it took.
fn wake_calendars(calendars: &crate::caldav::task::CalTasks, account_id: i64) {
    let calendars = calendars.clone();
    crate::tasks::spawn(async move { calendars.wake(account_id).await });
}

/// What a push of changed states told of that a worker follows: mail,
/// contacts (RFC 9610) or calendars (draft-ietf-jmap-calendars). One that
/// names a type jmap-client doesn't know fails to parse instead, and syncs
/// everything.
#[derive(Debug, Default, PartialEq, Eq)]
struct Pushed {
    mail: bool,
    contacts: bool,
    calendars: bool,
}

impl Pushed {
    /// What `changes` tell of what `interest` follows. Changes to other
    /// accounts of the sign-in, such as a shared mailbox's, are for their
    /// own workers.
    fn of(changes: &jmap_client::event_source::Changes, interest: &Interest) -> Self {
        let mut pushed = Self::default();
        for account in changes.changed_accounts() {
            let follows = |followed: &Option<String>| followed.as_deref() == Some(account.as_str());
            for (kind, _) in changes.changes(account).into_iter().flatten() {
                match kind {
                    jmap_client::DataType::AddressBook | jmap_client::DataType::ContactCard => {
                        pushed.contacts |= follows(&interest.contacts);
                    }
                    jmap_client::DataType::Calendar | jmap_client::DataType::CalendarEvent => {
                        pushed.calendars |= follows(&interest.calendars);
                    }
                    _ => pushed.mail |= interest.mail.is_none() || follows(&interest.mail),
                }
            }
        }
        pushed
    }

    /// What the worker does for it: a pass when it tells of mail, with
    /// contacts when it tells of them too, or contacts alone. Nothing when
    /// it tells of calendars alone, which their task syncs, or of nothing
    /// the worker follows.
    fn wake(&self) -> Option<Wake> {
        match *self {
            Self {
                mail: true,
                contacts,
                ..
            } => Some(Wake::Sync { contacts }),
            Self { contacts: true, .. } => Some(Wake::Contacts),
            _ => None,
        }
    }
}

fn finish_waiters(
    waiters: &mut Vec<tokio::sync::oneshot::Sender<std::result::Result<(), String>>>,
    result: std::result::Result<(), String>,
) {
    for waiter in waiters.drain(..) {
        let _ = waiter.send(result.clone());
    }
}

pub(crate) async fn persist_session(
    ctx: &SyncCtx,
    id: i64,
    connected: &ConnectedClient,
) -> Result<()> {
    let url = connected.base_url.clone();
    let remote = connected.account_id.clone();
    let can_create_top_level_mailbox = connected.may_create_top_level_mailbox;
    let max_delayed_send = if connected.supports_submission {
        i64::try_from(connected.max_delayed_send().await).unwrap_or(i64::MAX)
    } else {
        0
    };
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts
                 SET jmap_url=?2, jmap_account_id=?3, can_create_top_level_mailbox=?4,
                     jmap_max_delayed_send=?5
                 WHERE id=?1",
                params![
                    id,
                    url,
                    remote,
                    can_create_top_level_mailbox,
                    max_delayed_send
                ],
            )?;
            Ok(())
        })
        .await
}

fn role(value: Role) -> Option<&'static str> {
    match value {
        Role::Inbox => Some(roles::INBOX),
        Role::Archive => Some(roles::ARCHIVE),
        Role::Drafts => Some(roles::DRAFTS),
        Role::Sent => Some(roles::SENT),
        Role::Trash => Some(roles::TRASH),
        Role::Junk => Some(roles::SPAM),
        Role::Other(other) if other == roles::SCHEDULED => Some(roles::SCHEDULED),
        _ => None,
    }
}

/// The mailbox that is the account's archive by its name, where the server
/// gives none the role: one at the top level without a role of its own, as in
/// an Exchange account, that shows its mail and takes more. Someone who shares
/// their mailboxes may have an archive that isn't shared, so there none is.
fn archive_by_name(c: &ConnectedClient, mailboxes: &[Mailbox]) -> Option<String> {
    if c.shared || mailboxes.iter().any(|m| m.role() == Role::Archive) {
        return None;
    }
    mailboxes
        .iter()
        .filter(|mailbox| {
            mailbox.role() == Role::None
                && mailbox.parent_id().is_none()
                && mailbox
                    .my_rights()
                    .is_none_or(|rights| rights.may_read_items() && rights.may_add_items())
        })
        .filter_map(|mailbox| Some((mailbox.name()?, mailbox.id()?)))
        .filter(|(name, _)| roles::names_archive(name))
        .min()
        .map(|(_, id)| id.to_owned())
}

/// Keep the server's `mailbox` as the folder `path`, with what the user may do
/// there (RFC 8621 section 2, `myRights`). One whose mail they may not read
/// only holds the folders in it. Returns the folder's id.
pub(crate) fn keep_mailbox(
    conn: &Connection,
    account_id: i64,
    mailbox: &Mailbox,
    path: &str,
    role: Option<&str>,
) -> Result<i64> {
    let id = mailbox
        .id()
        .ok_or_else(|| CoreError::Jmap("the server sent a mailbox without an id".into()))?;
    let folder_id = repo::folders::upsert_jmap(conn, account_id, id, path, role)?;
    let rights = mailbox.my_rights();
    repo::folders::set_permissions(
        conn,
        folder_id,
        FolderPermissions {
            can_create_children: rights.is_some_and(|rights| rights.may_create_child()),
            can_rename: rights.is_some_and(|rights| rights.may_rename()),
            can_delete: rights.is_some_and(|rights| rights.may_delete()),
            mail: rights.map_or(MailRights::ALL, |rights| MailRights {
                add: rights.may_add_items(),
                remove: rights.may_remove_items(),
                mark_read: rights.may_set_seen(),
                set_keywords: rights.may_set_keywords(),
            }),
        },
    )?;
    if rights.is_some_and(|rights| !rights.may_read_items()) {
        repo::folders::keep_as_container(conn, folder_id)?;
    }
    Ok(folder_id)
}

pub(crate) async fn sync_mailboxes(
    ctx: &SyncCtx,
    local_account: i64,
    c: &ConnectedClient,
) -> Result<()> {
    let mailboxes = every_mailbox(c, get_mailboxes(c, None).await?).await?;
    store_mailboxes(ctx, local_account, c, mailboxes)
        .await
        .map(drop)
}

/// Keeps the mailboxes that the server gave as the account's folders, and
/// returns those.
async fn store_mailboxes(
    ctx: &SyncCtx,
    local_account: i64,
    c: &ConnectedClient,
    (state, mailboxes): Mailboxes,
) -> Result<Vec<repo::folders::Folder>> {
    let mut hierarchy = mailboxes
        .iter()
        .map(|mailbox| {
            Ok((
                mailbox
                    .id()
                    .ok_or_else(|| {
                        CoreError::Jmap("Mailbox/get returned an object without id".into())
                    })?
                    .to_owned(),
                (
                    mailbox
                        .name()
                        .ok_or_else(|| {
                            CoreError::Jmap("Mailbox/get returned an object without name".into())
                        })?
                        .to_owned(),
                    mailbox.parent_id().map(str::to_owned),
                ),
            ))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let listed = hierarchy.keys().cloned().collect::<HashSet<_>>();
    for (id, (_, parent)) in &mut hierarchy {
        if parent
            .as_ref()
            .is_some_and(|parent| !listed.contains(parent))
        {
            if !c.shared {
                return Err(CoreError::Jmap(format!(
                    "Mailbox {id} references a missing parent"
                )));
            }
            // The folder is shared, but not the one it's in.
            *parent = None;
        }
    }
    let mut standard_roles = HashMap::new();
    for mailbox in &mailboxes {
        if let Some(local_role) = role(mailbox.role()) {
            let mailbox_id = mailbox.id().ok_or_else(|| {
                CoreError::Jmap("Mailbox/get returned an object without id".into())
            })?;
            if let Some(previous) = standard_roles.insert(local_role, mailbox_id) {
                return Err(CoreError::Jmap(format!(
                    "Mailboxes {previous} and {mailbox_id} both advertise the {local_role} role"
                )));
            }
        }
    }
    let archive = archive_by_name(c, &mailboxes);
    let (changed, folders) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let allowed = |folders: &[repo::folders::Folder]| {
                folders
                    .iter()
                    .map(|folder| (folder.id, folder.selectable, folder.mail_rights))
                    .collect::<Vec<_>>()
            };
            let before = allowed(&repo::folders::list(&tx, Some(local_account))?);
            let mut local_ids = HashMap::with_capacity(mailboxes.len());
            for mailbox in mailboxes {
                let id = mailbox.id().ok_or_else(|| {
                    CoreError::Jmap("Mailbox/get returned an object without id".into())
                })?;
                let display_name = mailbox_path(id, &hierarchy)?;
                let local_id = keep_mailbox(
                    &tx,
                    local_account,
                    &mailbox,
                    &display_name,
                    if archive.as_deref() == Some(id) {
                        Some(roles::ARCHIVE)
                    } else {
                        role(mailbox.role())
                    },
                )?;
                local_ids.insert(id.to_owned(), local_id);
            }
            for (remote_id, (_, parent_remote_id)) in &hierarchy {
                let local_id = local_ids.get(remote_id).copied().ok_or_else(|| {
                    CoreError::Jmap(format!("Mailbox {remote_id} was not persisted"))
                })?;
                let parent_id = parent_remote_id
                    .as_ref()
                    .and_then(|parent| local_ids.get(parent))
                    .copied();
                repo::folders::set_parent(&tx, local_id, parent_id)?;
            }
            let mut stmt = tx.prepare(
                "SELECT id,jmap_id FROM folders WHERE account_id=?1 AND jmap_id IS NOT NULL",
            )?;
            let current = stmt
                .query_map(params![local_account], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, remote) in current {
                if !listed.contains(&remote) {
                    tx.execute(
                        &format!(
                            "UPDATE folders SET {} WHERE id=?1",
                            repo::folders::OFF_SERVER
                        ),
                        params![id],
                    )?;
                }
            }
            tx.execute(
                "INSERT INTO jmap_sync_state(account_id,mailbox_state) VALUES(?1,?2)
                 ON CONFLICT(account_id) DO UPDATE SET mailbox_state=excluded.mailbox_state",
                params![local_account, state],
            )?;
            let folders = repo::folders::list(&tx, Some(local_account))?;
            let changed = allowed(&folders) != before;
            tx.commit()?;
            Ok((changed, folders))
        })
        .await?;
    // The mail the app shows may allow something else now.
    if changed {
        ctx.bus.emit(if c.shared {
            CoreEvent::SharedMailboxesChanged
        } else {
            CoreEvent::MailUpdated {
                thread_ids: Vec::new(),
            }
        });
    }
    Ok(folders)
}

/// Mailboxes whose changes a count update takes at once; more start over
/// from the Inbox.
const MAX_COUNT_CHANGES: usize = 64;

/// Follows the changes to the account's mailboxes once the sync has caught
/// up. The server's unread counts are brought up to date for the mailboxes
/// Mailbox/changes reports since they were last read, and at first, or when
/// the server cannot tell, for the Inbox alone. Mailbox/get without ids makes
/// the server count every mailbox of a large account (see `get_mailboxes`),
/// so nothing else is asked. In an account shared with the user, the mail of
/// those mailboxes is checked too.
pub(crate) async fn follow_mailbox_changes(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<()> {
    let local_account = config.id;
    let (since, current, inbox, settling) = ctx
        .db
        .read(move |conn| {
            let (since, current) = conn
                .query_row(
                    "SELECT count_state, mailbox_state FROM jmap_sync_state
                     WHERE account_id = ?1",
                    params![local_account],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()?
                .unwrap_or_default();
            let inbox = repo::folders::by_role(conn, local_account, roles::INBOX)?
                .and_then(|folder| folder.jmap_id);
            let settling = repo::actions::counts_settling(conn, local_account)?;
            Ok((since, current, inbox, settling))
        })
        .await?;
    // `current` is the state this cycle's mailboxes were read at, before its
    // mail: what arrives later is still reported next time.
    let Some(current) = current else {
        return Ok(());
    };
    if settling || since.as_deref() == Some(current.as_str()) {
        return Ok(());
    }
    let changed = match since {
        Some(since) => {
            let mut request = c.request();
            request
                .changes_mailbox(since)
                .account_id(&c.account_id)
                .max_changes(MAX_COUNT_CHANGES);
            match c
                .send_single::<jmap_client::core::changes::ChangesResponse<Mailbox>>(request)
                .await
            {
                Ok(changes) if !changes.has_more_changes() => Some(
                    changes
                        .created()
                        .iter()
                        .chain(changes.updated())
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
                // Too much changed, or the server forgot that state.
                Ok(_) | Err(jmap_client::Error::Method(_)) => None,
                Err(error) => return Err(client::map_error(error)),
            }
        }
        None => None,
    };
    if c.shared {
        shares::check(ctx, config, c, changed.as_deref()).await?;
    }
    // Without the changes, any count kept may be out of date.
    let forget = changed.is_none();
    let ids = changed.unwrap_or_else(|| inbox.into_iter().collect());
    let counts = if ids.is_empty() {
        Vec::new()
    } else if c.shared {
        shares::unread(ctx, local_account, c, ids).await?
    } else {
        let mut request = c.request();
        request
            .get_mailbox()
            .account_id(&c.account_id)
            .ids(ids.iter().cloned())
            .properties([MailboxProperty::Id, MailboxProperty::UnreadEmails]);
        let mut response: MailboxGetResponse =
            c.send_single(request).await.map_err(client::map_error)?;
        response
            .take_list()
            .into_iter()
            .filter_map(|mailbox| {
                Some((
                    mailbox.id()?.to_owned(),
                    i64::try_from(mailbox.unread_emails()).ok()?,
                ))
            })
            .collect::<Vec<_>>()
    };
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed =
                forget && repo::folders::forget_server_only_unseen(&tx, local_account)?;
            for (remote_id, unread) in counts {
                if let Some(folder) = tx
                    .query_row(
                        "SELECT id FROM folders WHERE account_id = ?1 AND jmap_id = ?2",
                        params![local_account, remote_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                {
                    changed |= repo::folders::set_server_unseen(&tx, folder, unread)?;
                }
            }
            tx.execute(
                "UPDATE jmap_sync_state SET count_state = ?2 WHERE account_id = ?1",
                params![local_account, current],
            )?;
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::ServerOnlyUnreadChanged {
            account_id: local_account,
        });
    }
    Ok(())
}

/// Every mailbox of the account and the Mailbox state they share, when the
/// server gave `found` for all of them.
///
/// Asked for without ids, Stalwart returns no more mailboxes than its get
/// limit and says nothing of the rest. An answer that fills the limit is
/// checked against Mailbox/query and fetched again in pages.
async fn every_mailbox(c: &ConnectedClient, found: Mailboxes) -> Result<Mailboxes> {
    let limit = max_objects_in_get(c);
    if found.1.len() < limit {
        return Ok(found);
    }
    'restart: for _ in 0..MAX_QUERY_RESTARTS {
        let ids = query_all("Mailbox/query", |position| async move {
            let mut request = c.request();
            request
                .query_mailbox()
                .account_id(&c.account_id)
                .position(position)
                .limit(PAGE)
                .calculate_total(true);
            c.send_single::<QueryResponse>(request).await
        })
        .await?;
        let mut state: Option<String> = None;
        let mut mailboxes = Vec::with_capacity(ids.len());
        for page in ids.chunks(limit) {
            let (page_state, list) = get_mailboxes(c, Some(page)).await?;
            if state.get_or_insert_with(|| page_state.clone()) != &page_state {
                continue 'restart;
            }
            mailboxes.extend(list);
        }
        if let Some(state) = state {
            return Ok((state, mailboxes));
        }
    }
    Err(CoreError::Jmap(
        "mailboxes changed repeatedly while listing them; retrying later".into(),
    ))
}

async fn get_mailboxes(c: &ConnectedClient, ids: Option<&[String]>) -> Result<Mailboxes> {
    let mut request = c.request();
    ask_for_mailboxes(&mut request, c, ids);
    let mut response: MailboxGetResponse =
        c.send_single(request).await.map_err(client::map_error)?;
    Ok((response.take_state(), response.take_list()))
}

/// Adds the call for the mailboxes `ids`, or for all, to `request`.
fn ask_for_mailboxes(request: &mut Request<'_>, c: &ConnectedClient, ids: Option<&[String]>) {
    // Counters (totalEmails, unreadThreads, ...) are computed locally; asking
    // for them makes the server count every mailbox of a large account.
    let get = request.get_mailbox().account_id(&c.account_id).properties([
        MailboxProperty::Id,
        MailboxProperty::Name,
        MailboxProperty::ParentId,
        MailboxProperty::Role,
        MailboxProperty::MyRights,
    ]);
    if let Some(ids) = ids {
        get.ids(ids.iter().cloned());
    }
}

fn mailbox_path(id: &str, hierarchy: &HashMap<String, (String, Option<String>)>) -> Result<String> {
    let mut parts = Vec::new();
    let mut current = Some(id);
    let mut visited = HashSet::new();
    while let Some(id) = current {
        if !visited.insert(id.to_owned()) {
            return Err(CoreError::Jmap(format!(
                "Mailbox hierarchy contains a cycle at {id}"
            )));
        }
        let Some((name, parent)) = hierarchy.get(id) else {
            break;
        };
        parts.push(name.clone());
        current = parent.as_deref();
    }
    parts.reverse();
    if parts.is_empty() {
        Ok("Mailbox".into())
    } else {
        Ok(parts.join(" / "))
    }
}

/// The Emails a full sync goes through: the account's mail history, reaching
/// back to the oldest message an earlier server or protocol of the account
/// left here, so it can be matched with its copy on this server.
async fn full_sync_ids(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<Vec<String>> {
    // Mail only in the folders this device leaves out isn't listed (#253).
    let left_out = left_out(ctx, config)
        .await?
        .into_iter()
        .filter_map(|folder| folder.jmap_id)
        .collect::<Vec<_>>();
    let outside = (!left_out.is_empty())
        .then(|| jmap_client::email::query::Filter::in_mailbox_other_than(left_out));
    let Some(cutoff) = config.settings.mail_history.cutoff_ms_at(now_ms()) else {
        return query_ids(c, None, outside).await;
    };
    let account_id = config.id;
    let oldest_leftover = ctx
        .db
        .read(move |conn| {
            Ok(repo::messages::jmap_leftovers(conn, account_id)?
                .into_iter()
                .map(|leftover| leftover.received_at)
                .min())
        })
        .await?;
    // A day's margin covers servers recording slightly different times.
    let received_after = oldest_leftover.map_or(cutoff, |oldest| {
        cutoff.min(oldest.saturating_sub(24 * 60 * 60 * 1000))
    });
    query_ids(c, Some(received_after), outside).await
}

/// The ids of the folders of the account this device leaves out of its sync
/// (#253).
async fn left_out_ids(ctx: &SyncCtx, config: &AccountConfig) -> Result<Vec<i64>> {
    Ok(left_out(ctx, config)
        .await?
        .into_iter()
        .map(|folder| folder.id)
        .collect())
}

/// The folders of the account this device leaves out of its sync (#253).
async fn left_out(ctx: &SyncCtx, config: &AccountConfig) -> Result<Vec<repo::folders::Folder>> {
    let account_id = config.id;
    let unsynced = config.settings.unsynced_folders.clone();
    ctx.db
        .read(move |conn| repo::folders::left_out(conn, account_id, &unsynced))
        .await
}

/// The Email state an unfinished full sync started from.
async fn unfinished_full_sync(ctx: &SyncCtx, id: i64) -> Result<Option<String>> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT full_sync_state FROM jmap_sync_state WHERE account_id=?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
        })
        .await
}

/// Starts a full sync from the server's current Email state. Recording the
/// state first lets an interrupted run resume: checkpointing that older state
/// at the end is safe because Email/changes then repeats whatever changed
/// meanwhile.
async fn begin_full_sync(ctx: &SyncCtx, id: i64, c: &ConnectedClient) -> Result<String> {
    let state = current_email_state(c).await?;
    let started = state.clone();
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO jmap_sync_state(account_id,full_sync_state) VALUES(?1,?2)
                 ON CONFLICT(account_id) DO UPDATE SET full_sync_state=excluded.full_sync_state",
                params![id, started],
            )?;
            tx.execute(
                "DELETE FROM jmap_full_sync_stored WHERE account_id=?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(state)
}

async fn full_sync_stored(ctx: &SyncCtx, id: i64) -> Result<HashSet<String>> {
    ctx.db
        .read(move |conn| {
            let mut stmt =
                conn.prepare("SELECT email_id FROM jmap_full_sync_stored WHERE account_id=?1")?;
            Ok(stmt
                .query_map(params![id], |r| r.get(0))?
                .collect::<rusqlite::Result<HashSet<String>>>()?)
        })
        .await
}

pub(super) async fn saved_email_state(ctx: &SyncCtx, id: i64) -> Result<Option<String>> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT email_state FROM jmap_sync_state WHERE account_id=?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
        })
        .await
}

/// Every Email received after `received_after` (ms) that all of `also` match,
/// newest first.
async fn query_ids(
    c: &ConnectedClient,
    received_after: Option<i64>,
    also: impl IntoIterator<Item = jmap_client::email::query::Filter>,
) -> Result<Vec<String>> {
    let conditions = received_after
        .map(|value| jmap_client::email::query::Filter::after(value / 1000))
        .into_iter()
        .chain(also)
        .collect::<Vec<_>>();
    query_all("Email/query", |position| {
        let conditions = conditions.clone();
        async move {
            let mut request = c.request();
            let query = request
                .query_email()
                .account_id(&c.account_id)
                .position(position)
                .limit(PAGE)
                .calculate_total(true)
                .sort([jmap_client::email::query::Comparator::received_at().descending()]);
            match <[_; 1]>::try_from(conditions) {
                Ok([condition]) => {
                    query.filter(condition);
                }
                Err(conditions) if !conditions.is_empty() => {
                    query.filter(jmap_client::core::query::Filter::and(conditions));
                }
                Err(_) => {}
            }
            c.send_single::<QueryResponse>(request).await
        }
    })
    .await
}

/// Pages through a query until it has every id, starting over whenever the
/// results change underneath it.
async fn query_all<F, Fut>(name: &str, mut page: F) -> Result<Vec<String>>
where
    F: FnMut(i32) -> Fut,
    Fut: Future<Output = jmap_client::Result<QueryResponse>>,
{
    'restart: for _ in 0..MAX_QUERY_RESTARTS {
        let mut ids = Vec::new();
        let mut query_state: Option<String> = None;
        let mut expected_total: Option<usize> = None;
        loop {
            let position = i32::try_from(ids.len())
                .map_err(|_| CoreError::Jmap(format!("{name} result set is too large")))?;
            let mut response = page(position).await.map_err(client::map_error)?;
            let response_state = response.query_state().to_owned();
            let total = response
                .total()
                .ok_or_else(|| CoreError::Jmap(format!("{name} omitted its requested total")))?;
            if response.position() != position
                || query_state
                    .as_ref()
                    .is_some_and(|state| state != &response_state)
                || expected_total.is_some_and(|expected| expected != total)
            {
                continue 'restart;
            }
            query_state.get_or_insert(response_state);
            expected_total.get_or_insert(total);
            let page = response.take_ids();
            if page.is_empty() && ids.len() < total {
                continue 'restart;
            }
            ids.extend(page);
            if ids.len() == total {
                let unique = ids.iter().collect::<HashSet<_>>();
                if unique.len() != ids.len() {
                    continue 'restart;
                }
                return Ok(ids);
            }
            if ids.len() > total {
                continue 'restart;
            }
        }
    }
    Err(CoreError::Jmap(format!(
        "{name} results changed repeatedly while paging; retrying later"
    )))
}

/// The Emails created or changed since `state`, those destroyed, and the
/// state all that leads to.
pub(super) async fn changes(
    c: &ConnectedClient,
    mut state: String,
) -> Result<(Vec<String>, Vec<String>, String)> {
    let mut ids = Vec::new();
    let mut destroyed = Vec::new();
    for _ in 0..MAX_CHANGE_PAGES {
        let previous_state = state.clone();
        let mut response = match c.email_changes(state.clone(), PAGE).await {
            Ok(response) => response,
            Err(jmap_client::Error::Method(method))
                if method.p_type == MethodErrorType::CannotCalculateChanges =>
            {
                return Err(CoreError::Jmap("cannotCalculateChanges".into()));
            }
            Err(error) => return Err(client::map_error(error)),
        };
        ids.extend(response.take_created());
        ids.extend(response.take_updated());
        destroyed.extend(response.take_destroyed());
        let more = response.has_more_changes();
        state = response.new_state().to_owned();
        if !more {
            ids.sort();
            ids.dedup();
            destroyed.sort();
            destroyed.dedup();
            return Ok((ids, destroyed, state));
        }
        if state == previous_state {
            return Err(CoreError::Jmap(
                "Email/changes did not advance its state while reporting more changes".into(),
            ));
        }
    }
    Err(CoreError::Jmap(
        "Email/changes exceeded the pagination safety limit".into(),
    ))
}

async fn current_email_state(c: &ConnectedClient) -> Result<String> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids(Vec::<String>::new())
        .properties([EmailProperty::Id]);
    let mut response: EmailGetResponse = c.send_single(request).await.map_err(client::map_error)?;
    Ok(response.take_state())
}

/// Headers read as text with every Email's metadata.
const TEXT_HEADERS: [&str; 7] = [
    "Auto-Submitted",
    "List-Id",
    "Precedence",
    "Importance",
    "X-Priority",
    "X-MSMail-Priority",
    "Priority",
];

/// The name `name` is fetched under: as [`TEXT_HEADERS`] spells it, when it
/// is one of them, which servers name in the case asked for.
fn fetched_header_name(name: &str) -> &str {
    TEXT_HEADERS
        .iter()
        .find(|known| known.eq_ignore_ascii_case(name))
        .copied()
        .unwrap_or(name)
}

/// The values of the headers rules test (#238), as fetched with an Email.
fn rule_header_values(email: &Email, names: &[String]) -> Vec<(String, String)> {
    names
        .iter()
        .filter_map(|name| {
            header_text(email, fetched_header_name(name))
                .map(|value| (name.clone(), value.to_owned()))
        })
        .collect()
}

/// What Email/get asks for, with the headers `rule_headers` that the
/// account's rules test.
fn header_properties(rule_headers: &[String]) -> Vec<EmailProperty> {
    vec![
        EmailProperty::Id,
        EmailProperty::BlobId,
        EmailProperty::ThreadId,
        EmailProperty::MailboxIds,
        EmailProperty::Keywords,
        EmailProperty::Size,
        EmailProperty::ReceivedAt,
        EmailProperty::MessageId,
        EmailProperty::InReplyTo,
        EmailProperty::References,
        EmailProperty::From,
        EmailProperty::ReplyTo,
        EmailProperty::To,
        EmailProperty::Cc,
        EmailProperty::Bcc,
        EmailProperty::Subject,
        EmailProperty::SentAt,
        // Not `attachments`: see `list_attachments`.
        EmailProperty::HasAttachment,
        EmailProperty::Preview,
    ]
    .into_iter()
    .chain(
        TEXT_HEADERS
            .into_iter()
            .map(|name| EmailProperty::Header(Header::as_text(name, false))),
    )
    .chain(RECEIPT_HEADERS.map(|name| EmailProperty::Header(Header::as_raw(name, true))))
    .chain(
        rule_headers
            .iter()
            .filter(|name| fetched_header_name(name) == name.as_str())
            .map(|name| EmailProperty::Header(Header::as_text(name.as_str(), false))),
    )
    .collect()
}

/// The fields a read receipt request is read from (RFC 8098 section 2),
/// fetched raw so the MIME parser reads them as it does IMAP's.
const RECEIPT_HEADERS: [&str; 3] = [
    "Return-Path",
    "Disposition-Notification-To",
    "Disposition-Notification-Options",
];

/// Where the message asks a read receipt to go, and whether RFC 8098
/// section 2.1 wants the user's confirmation first.
fn receipt_request(email: &Email) -> (Vec<Address>, bool) {
    raw_header_block(email, &RECEIPT_HEADERS)
        .and_then(|block| crate::mime::parse_header_block(block.as_bytes()).ok())
        .map(|headers| (headers.receipt_to, headers.receipt_confirm))
        .unwrap_or_default()
}

/// The fields `names` of an email fetched raw and all (`Header::as_raw(name,
/// true)`), as a header block the MIME parser reads; None without any.
fn raw_header_block(email: &Email, names: &[&str]) -> Option<String> {
    let mut block = String::new();
    for name in names {
        let values = match email.header(&Header::as_raw(*name, true)) {
            Some(HeaderValue::AsTextAll(values)) => values.clone(),
            Some(HeaderValue::AsText(value)) => vec![value.clone()],
            _ => Vec::new(),
        };
        for value in values {
            // A raw value starts after the colon, folding included.
            block.push_str(name);
            block.push(':');
            block.push_str(&value);
            block.push_str("\r\n");
        }
    }
    if block.is_empty() {
        return None;
    }
    block.push_str("\r\n");
    Some(block)
}

/// RFC 9007 and the IANA keyword registry spell it in lowercase for JMAP.
const MDN_SENT: &str = "$mdnsent";

fn header_text<'a>(email: &'a Email, name: &str) -> Option<&'a str> {
    match email.header(&Header::as_text(name, false)) {
        Some(HeaderValue::AsText(value)) => Some(value.trim()),
        _ => None,
    }
}

fn automated_email(email: &Email) -> bool {
    header_text(email, "Auto-Submitted")
        .is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("no"))
        || header_text(email, "List-Id").is_some_and(|value| !value.is_empty())
        || header_text(email, "Precedence").is_some_and(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "bulk" | "list" | "junk"
            )
        })
}

/// `live_since` is the receipt time from which new mail counts as arriving
/// live (see [`crate::sync::ingest::live_since`]); only that notifies. `news`
/// are the first changes when they were asked for already.
async fn sync_emails(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    live_since: i64,
    news: Option<News>,
) -> Result<()> {
    let account_id = config.id;
    let mut listed = ctx.jmap_sends.so_far();
    let unfinished = unfinished_full_sync(ctx, account_id).await?;
    let mut saved = saved_email_state(ctx, account_id).await?;
    // The user may have asked for another history meanwhile.
    let news = news.filter(|news| unfinished.is_none() && saved.as_ref() == Some(&news.since));
    // New mail whose rules wait for its body, which comes once the pages
    // are stored.
    let mut waiting = Vec::new();
    let (mut came, mut went) = (HashSet::new(), Vec::new());
    if let Some(mut news) = news {
        listed = news.asked;
        news.emails = without_left_out_emails(ctx, config, news.emails).await?;
        came.extend(
            news.emails
                .iter()
                .filter_map(|email| email.id().map(str::to_owned)),
        );
        went = news.destroyed;
        let page = Page {
            emails: news.emails,
            asked: Some(news.asked),
        };
        let rules = Some(news.rule_headers);
        if !page.emails.is_empty() {
            waiting = persist_emails(ctx, config, page, false, None, live_since, rules).await?;
        }
        if !news.more {
            fetch_waiting_bodies(ctx, config, c, waiting).await;
            went.sort();
            went.dedup();
            return finish_email_sync(ctx, config, (came, listed), went, news.state, false).await;
        }
        // The rest of the changes go on from there.
        saved = Some(news.state);
    }
    let (ids, mut destroyed, checkpoint_state, full) = match unfinished {
        Some(state) => (
            full_sync_ids(ctx, config, c).await?,
            Vec::new(),
            state,
            true,
        ),
        None => match saved {
            Some(state) => match changes(c, state).await {
                Ok((ids, destroyed, state)) => (ids, destroyed, state, false),
                Err(CoreError::Jmap(value)) if value == "cannotCalculateChanges" => {
                    let state = begin_full_sync(ctx, account_id, c).await?;
                    (
                        full_sync_ids(ctx, config, c).await?,
                        Vec::new(),
                        state,
                        true,
                    )
                }
                Err(error) => return Err(error),
            },
            None => {
                let state = begin_full_sync(ctx, account_id, c).await?;
                (
                    full_sync_ids(ctx, config, c).await?,
                    Vec::new(),
                    state,
                    true,
                )
            }
        },
    };
    // New mail only in the folders this device leaves out doesn't download
    // (#253). A full sync's query already leaves it out.
    let ids = if full {
        ids
    } else {
        without_left_out_mail(ctx, config, c, ids).await?
    };
    // A full sync downloads the account's mail history. Older mail it lists
    // only replaces what an earlier server left here.
    let insert_after = if full {
        config.settings.mail_history.cutoff_ms_at(now_ms())
    } else {
        None
    };
    // A full sync that stopped midway skips what it already stored.
    let stored = if full {
        full_sync_stored(ctx, account_id).await?
    } else {
        HashSet::new()
    };
    let (skipped, ids): (Vec<_>, Vec<_>) = ids.into_iter().partition(|id| stored.contains(id));
    // Each Email/get page is committed on its own while the next one is in
    // flight: a first sync fills the mailbox newest first instead of showing
    // nothing until the whole history is downloaded. The email state is only
    // checkpointed once every page is stored.
    let mut remote_ids = skipped.into_iter().collect::<HashSet<_>>();
    // A full sync lists what is there now by itself.
    if !full {
        remote_ids.extend(came);
        destroyed.extend(went);
    }
    remote_ids.reserve(ids.len());
    let rule_headers = ctx
        .db
        .read(move |conn| crate::rules::header_names(conn, account_id))
        .await?;
    let mut pages = HeaderPages {
        ids: &ids,
        position: 0,
        size: max_objects_in_get(c),
        rule_headers: &rule_headers,
    };
    // Held until the last page is stored. A check brings one page at most.
    let bulk_writes = (full || ids.len() > pages.size).then(|| ctx.db.bulk_writes());
    let mut asked = ctx.jmap_sends.so_far();
    let mut fetched = pages.next(c).await?;
    while let Some((emails, not_found)) = fetched.take() {
        destroyed.extend(not_found);
        remote_ids.extend(
            emails
                .iter()
                .filter_map(|email| email.id().map(str::to_owned)),
        );
        let page = Page {
            emails,
            asked: Some(asked),
        };
        asked = ctx.jmap_sends.so_far();
        let rule_headers = Some(rule_headers.clone());
        let persist = async {
            if bulk_writes.is_some() {
                ctx.db.bulk_turn().await;
            }
            persist_emails(
                ctx,
                config,
                page,
                full,
                insert_after,
                live_since,
                rule_headers,
            )
            .await
        };
        let (next, persisted) = tokio::join!(pages.next(c), persist);
        waiting.extend(persisted?);
        fetched = next?;
    }
    drop(bulk_writes);
    fetch_waiting_bodies(ctx, config, c, waiting).await;
    destroyed.sort();
    destroyed.dedup();
    finish_email_sync(
        ctx,
        config,
        (remote_ids, listed),
        destroyed,
        checkpoint_state,
        full,
    )
    .await
}

/// `emails` of the first changes, but for mail that isn't here yet and is only
/// in the mailboxes this device leaves out (#253).
async fn without_left_out_emails(
    ctx: &SyncCtx,
    config: &AccountConfig,
    emails: Vec<Email>,
) -> Result<Vec<Email>> {
    let left_out = left_out_mailboxes(ctx, config).await?;
    if left_out.is_empty() || emails.is_empty() {
        return Ok(emails);
    }
    let account_id = config.id;
    let ids = emails
        .iter()
        .filter_map(|email| email.id().map(str::to_owned))
        .collect::<Vec<_>>();
    let here = ctx
        .db
        .read(move |conn| repo::messages::stored_jmap_ids(conn, account_id, &ids))
        .await?;
    Ok(emails
        .into_iter()
        .filter(|email| {
            email.id().is_some_and(|id| here.contains(id)) || is_outside(email, &left_out)
        })
        .collect())
}

/// The mailboxes this device leaves out of the account's sync.
async fn left_out_mailboxes(ctx: &SyncCtx, config: &AccountConfig) -> Result<HashSet<String>> {
    Ok(left_out(ctx, config)
        .await?
        .into_iter()
        .filter_map(|folder| folder.jmap_id)
        .collect())
}

/// Whether the Email is in a mailbox other than those `left_out`.
fn is_outside(email: &Email, left_out: &HashSet<String>) -> bool {
    email
        .mailbox_ids()
        .iter()
        .any(|mailbox| !left_out.contains(*mailbox))
}

/// `ids` from Email/changes, but those of mail that isn't here yet and is only
/// in the mailboxes this device leaves out (#253), as their `mailboxIds`
/// tell. Mail here keeps up with every change, wherever it is now.
async fn without_left_out_mail(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    ids: Vec<String>,
) -> Result<Vec<String>> {
    let left_out = left_out_mailboxes(ctx, config).await?;
    if left_out.is_empty() || ids.is_empty() {
        return Ok(ids);
    }
    let account_id = config.id;
    let asked = ids.clone();
    let here = ctx
        .db
        .read(move |conn| repo::messages::stored_jmap_ids(conn, account_id, &asked))
        .await?;
    let new = ids
        .iter()
        .filter(|id| !here.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    let mut wanted = HashSet::new();
    for page in new.chunks(max_objects_in_get(c)) {
        let mut request = c.request();
        request
            .get_email()
            .account_id(&c.account_id)
            .ids(page.iter().cloned())
            .properties([EmailProperty::MailboxIds]);
        let mut response: EmailGetResponse =
            c.send_single(request).await.map_err(client::map_error)?;
        // Mail no longer there needs nothing.
        for email in response.take_list() {
            if is_outside(&email, &left_out)
                && let Some(id) = email.id()
            {
                wanted.insert(id.to_owned());
            }
        }
    }
    Ok(ids
        .into_iter()
        .filter(|id| here.contains(id) || wanted.contains(id))
        .collect())
}

/// Whether the folder is synced again and hasn't caught up yet (#253).
fn catches_up(folder: &repo::folders::Folder, unsynced: &BTreeSet<String>) -> bool {
    folder.jmap_id.is_some() && !folder.backfill_done && repo::folders::syncs(folder, unsynced)
}

/// Checks the folders left out that were opened since the last pass, which
/// `opened` holds, and catches up those synced again (#253). The store keeps
/// which ones must catch up, so a restart doesn't lose them. A pass that fails
/// leaves both to the next.
async fn check_folders(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    opened: &FolderChecks,
) -> Result<()> {
    let account_id = config.id;
    let unsynced = config.settings.unsynced_folders.clone();
    let resynced = ctx
        .db
        .read(move |conn| {
            Ok(repo::folders::list(conn, Some(account_id))?
                .into_iter()
                .filter(|folder| catches_up(folder, &unsynced))
                .map(|folder| folder.id)
                .collect::<Vec<_>>())
        })
        .await?;
    let asked = std::mem::take(
        &mut *opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let checks = asked
        .iter()
        .chain(&resynced)
        .copied()
        .collect::<HashSet<_>>();
    if checks.is_empty() {
        return Ok(());
    }
    if let Err(error) = check_left_out(ctx, config, c, &checks).await {
        opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(asked);
        return Err(error);
    }
    if resynced.is_empty() {
        return Ok(());
    }
    // The mail that came no longer counts as only on the server.
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed = false;
            for folder_id in resynced {
                changed |= repo::folders::set_backfill(&tx, folder_id, None, true)?;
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

/// Checks the folders in `checks` that this device leaves out of its sync,
/// as they're opened, or catches up those synced again (#253): the mail in
/// each inside the account's mail history that isn't here yet downloads, and
/// mail here that the folder no longer lists is read again, which moves it
/// or finds it gone.
async fn check_left_out(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    checks: &HashSet<i64>,
) -> Result<()> {
    let account_id = config.id;
    let wanted = checks.iter().copied().collect::<Vec<_>>();
    let mailboxes = ctx
        .db
        .read(move |conn| {
            let mut mailboxes = Vec::new();
            for folder_id in wanted {
                if let Some(folder) = repo::folders::get(conn, folder_id)?
                    && folder.account_id == account_id
                    && folder.selectable
                    && let Some(mailbox) = folder.jmap_id
                {
                    mailboxes.push((folder.id, mailbox));
                }
            }
            Ok(mailboxes)
        })
        .await?;
    let history = Span {
        from: config.settings.mail_history.cutoff_ms_at(now_ms()),
        to: None,
    };
    for (folder_id, mailbox) in mailboxes {
        let (listed_only, here_only) = compare(ctx, c, folder_id, &mailbox, history).await?;
        let ids = [listed_only, here_only].concat();
        read_again(ctx, config, c, &ids, history.from).await?;
    }
    Ok(())
}

/// Lists the mail of `mailbox` received within `span`, and compares it with
/// its folder here. Returns what isn't here yet, newest first, and what is
/// here but the mailbox doesn't list.
pub(super) async fn compare(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    folder_id: i64,
    mailbox: &str,
    span: Span,
) -> Result<(Vec<String>, Vec<String>)> {
    use jmap_client::email::query::Filter;
    let inside = std::iter::once(Filter::in_mailbox(mailbox))
        .chain(span.to.map(|to| Filter::before(to / 1000)));
    let listed = query_ids(c, span.from, inside).await?;
    let here = ctx
        .db
        .read(move |conn| repo::messages::jmap_ids_in_folder(conn, folder_id, span.from, span.to))
        .await?;
    let listed_set = listed.iter().collect::<HashSet<_>>();
    let here_set = here.iter().collect::<HashSet<_>>();
    let listed_only = listed.iter().filter(|id| !here_set.contains(id)).cloned();
    let here_only = here.iter().filter(|id| !listed_set.contains(id)).cloned();
    Ok((listed_only.collect(), here_only.collect()))
}

/// Reads the Emails `ids` as the server has them now, and removes those it no
/// longer has. Mail received before `since` that isn't here stays away. What
/// this finds is never new mail: no rules, no notices.
pub(super) async fn read_again(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    ids: &[String],
    since: Option<i64>,
) -> Result<()> {
    let account_id = config.id;
    let mut pages = HeaderPages {
        ids,
        position: 0,
        size: max_objects_in_get(c),
        rule_headers: &[],
    };
    let mut gone = Vec::new();
    let mut asked = ctx.jmap_sends.so_far();
    while let Some((emails, not_found)) = pages.next(c).await? {
        gone.extend(not_found);
        let page = Page {
            emails,
            asked: Some(asked),
        };
        persist_emails(ctx, config, page, false, since, i64::MAX, None).await?;
        asked = ctx.jmap_sends.so_far();
    }
    if gone.is_empty() {
        return Ok(());
    }
    let open_drafts = ctx.open_drafts.clone();
    let (thread_ids, stale_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed_threads = HashSet::new();
            let mut stale_paths = Vec::new();
            delete_destroyed(
                &tx,
                &open_drafts,
                account_id,
                gone,
                &mut changed_threads,
                &mut stale_paths,
            )?;
            for thread_id in &changed_threads {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            tx.commit()?;
            Ok((changed_threads.into_iter().collect::<Vec<_>>(), stale_paths))
        })
        .await?;
    publish_changes(ctx, thread_ids, stale_paths).await;
    Ok(())
}

/// The header pages of one sync run, newest first.
struct HeaderPages<'a> {
    ids: &'a [String],
    position: usize,
    size: usize,
    /// Headers the account's rules test, fetched too.
    rule_headers: &'a [String],
}

impl HeaderPages<'_> {
    /// The next page of headers and the ids the server no longer has. A page
    /// the server doesn't answer in time is asked for again in halves, and
    /// later pages keep the smaller size, so a slow server still makes
    /// progress.
    async fn next(&mut self, c: &ConnectedClient) -> Result<Option<(Vec<Email>, Vec<String>)>> {
        while self.position < self.ids.len() {
            let end = self.ids.len().min(self.position + self.size);
            match fetch_headers(c, &self.ids[self.position..end], self.rule_headers).await {
                Ok(page) => {
                    self.position = end;
                    return Ok(Some(page));
                }
                Err(error) if client::is_timeout(&error) && end - self.position > 1 => {
                    self.size = (end - self.position) / 2;
                    tracing::debug!(
                        size = self.size,
                        "JMAP header page timed out; asking for fewer"
                    );
                }
                Err(error) => return Err(client::map_error(error)),
            }
        }
        Ok(None)
    }
}

async fn fetch_headers(
    c: &ConnectedClient,
    ids: &[String],
    rule_headers: &[String],
) -> jmap_client::Result<(Vec<Email>, Vec<String>)> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids(ids.iter().cloned())
        .properties(header_properties(rule_headers));
    let mut response: EmailGetResponse = c.send_single(request).await?;
    Ok((response.take_list(), response.take_not_found()))
}

fn addresses(values: Option<&[jmap_client::email::EmailAddress]>) -> Vec<Address> {
    values
        .unwrap_or_default()
        .iter()
        .map(|value| Address {
            name: value.name().and_then(crate::mime::display_name),
            email: value.email().to_owned(),
        })
        .collect()
}

/// How a message's folders rank as its home: the lowest is.
fn home_rank(role: Option<&str>) -> u8 {
    match role {
        Some(roles::INBOX) => 0,
        Some(roles::DRAFTS) => 1,
        // Mail that waits to go out is at home there, labels or not.
        Some(roles::SCHEDULED) => 2,
        Some(roles::SENT) => 3,
        Some(roles::ARCHIVE) => 4,
        Some(roles::TRASH) => 6,
        Some(roles::SPAM) => 7,
        _ => 5,
    }
}

fn primary(folders: &[repo::folders::Folder]) -> Option<&repo::folders::Folder> {
    folders
        .iter()
        .min_by_key(|folder| home_rank(folder.role.as_deref()))
}

/// Whether mail in these folders, each with its role, was thrown away: it is
/// nowhere else then (RFC 8621 section 4.6).
fn is_thrown_away(filed: &[(i64, Option<String>)]) -> bool {
    filed
        .iter()
        .all(|(_, role)| matches!(role.as_deref(), Some(roles::TRASH | roles::SPAM)))
}

/// The folders a message is in here once the server has it in `there`, its
/// home first. Its queued moves and copies still count, and so does what
/// another device did to the rest of its mailboxes.
fn with_queued_moves(
    conn: &Connection,
    message_id: i64,
    there: &[repo::folders::Folder],
) -> Result<Vec<i64>> {
    let there = there.iter().map(|folder| (folder.id, folder.role.clone()));
    let mut filed: Vec<_> = there.clone().collect();
    let mut home = None;
    let moved = repo::actions::jmap_moved_between(conn, message_id)?;
    if !moved.is_empty() {
        repo::actions::note_server_moved(conn, message_id)?;
        let here = repo::messages::filed_in(conn, message_id)?;
        home = here.first().map(|(id, _)| *id);
        let thrown_away = is_thrown_away(&here);
        let ours = |(id, _): &(i64, Option<String>)| thrown_away || moved.contains(id);
        filed.retain(|folder| !ours(folder));
        filed.extend(here.into_iter().filter(ours));
        // A later move went first, and another device moved it on since.
        if filed.is_empty() {
            filed.extend(there);
        }
    }
    filed.sort_by_key(|(id, role)| (Some(*id) != home, home_rank(role.as_deref())));
    Ok(filed.into_iter().map(|(id, _)| id).collect())
}

fn first(values: Option<&[String]>) -> Option<String> {
    values.and_then(|values| values.first()).cloned()
}

/// Stores a page of headers. A full sync also records each message as
/// stored, so an interrupted run need not fetch it again. An Email received
/// before `insert_after` only updates a message already here. Rules sort mail
/// new here (#238) with `rules`, the headers they test fetched with it, unless
/// it is None: what a search on the server finds is never new mail. With them,
/// mail new here that is only in the folders this device leaves out by now
/// stays away (#253), also when the pass began before the change. An Email of a
/// message that is being sent, or was since the page was asked for, stays for
/// the next pass (see [`sends`]). Returns the new mail whose rules wait
/// for its body.
async fn persist_emails(
    ctx: &SyncCtx,
    config: &AccountConfig,
    page: Page,
    full_sync: bool,
    insert_after: Option<i64>,
    live_since: i64,
    rules: Option<Vec<String>>,
) -> Result<Vec<i64>> {
    let account_id = config.id;
    let shared = config.jmap_shared_mailbox();
    let Page { emails, asked } = page;
    let sends = ctx.jmap_sends.clone();
    let open_drafts = ctx.open_drafts.clone();
    let (thread_ids, notified_threads, stale_paths, waiting, left) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let settings = repo::settings::get(&tx)?;
            // `config` is from the start of the pass, and the user may have left
            // a folder out since.
            let left_out = match repo::accounts::get_config(&tx, account_id)? {
                Some(stored) if rules.is_some() => {
                    repo::folders::left_out(&tx, account_id, &stored.settings.unsynced_folders)?
                        .into_iter()
                        .map(|folder| folder.id)
                        .collect::<HashSet<_>>()
                }
                _ => HashSet::new(),
            };
            let mut waiting = Vec::new();
            let mut left = Vec::new();
            let sending = match asked {
                Some(asked) => sends.under_way(&tx, account_id, asked)?,
                None => HashSet::new(),
            };
            let (outgoing_learning_since, incoming_learning_since) =
                repo::contacts::learning_boundaries(&tx, account_id, now_ms())?;
            let account_emails = repo::sender_identities::own_addresses(&tx, account_id)?;
            let nobody_got = repo::actions::refused_and_leaving(&tx, account_id)?;
            let mut changed_threads = HashSet::new();
            // Threads queued for a new-mail notification, once each.
            let mut notified_threads = Vec::new();
            let mut stale_paths = Vec::new();
            // Rules sort new mail (#238): what changes report, and what a
            // full sync after the changes ran out finds received since the
            // account last caught up. A first full sync finds only history.
            let sorter = crate::rules::Sorter::load(&tx, account_id)?;
            let caught_up_at = if full_sync {
                tx.query_row(
                    "SELECT caught_up_at FROM accounts WHERE id = ?1",
                    params![account_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?
            } else {
                None
            };

            for email in emails {
                let remote_id = email
                    .id()
                    .map(str::to_owned)
                    .ok_or_else(|| CoreError::Jmap("Email/get returned an object without id".into()))?;
                let mut folders = Vec::new();
                for mailbox_id in email.mailbox_ids() {
                    match repo::folders::by_jmap_id(&tx, account_id, mailbox_id)? {
                        Some(folder) => folders.push(folder),
                        // One that isn't shared with the user, which servers
                        // needn't leave out.
                        None if shared => {}
                        None => {
                            return Err(CoreError::Jmap(format!(
                                "Email {remote_id} references mailbox {mailbox_id} before it was synchronized"
                            )));
                        }
                    }
                }
                if shared && folders.is_empty() {
                    // It isn't among what the user sees. If its mailbox has
                    // only just been shared, `shares::check` brings it once
                    // that is listed.
                    delete_destroyed(
                        &tx,
                        &open_drafts,
                        account_id,
                        vec![remote_id],
                        &mut changed_threads,
                        &mut stale_paths,
                    )?;
                    continue;
                }
                let primary_folder = primary(&folders).ok_or_else(|| {
                    CoreError::Jmap(format!(
                        "Email {remote_id} does not belong to a synchronized mailbox"
                    ))
                })?;
                let mut folder_ids = folders.iter().map(|folder| folder.id).collect::<Vec<_>>();
                let message_id = first(email.message_id());
                let subject = email.subject().unwrap_or_default().to_owned();
                let date = email
                    .received_at()
                    .ok_or_else(|| {
                        CoreError::Jmap(format!(
                            "Email/get omitted receivedAt for Email {remote_id}"
                        ))
                    })?
                    .saturating_mul(1000);
                let size = i64::try_from(email.size()).map_err(|_| {
                    CoreError::Jmap(format!("Email {remote_id} size exceeds local limits"))
                })?;
                let linked = repo::messages::by_jmap_id(&tx, account_id, &remote_id)?;
                // An Email never changes, so a message linked to it holds what
                // the server has.
                let same_email = linked.is_some();
                let in_drafts = folders
                    .iter()
                    .any(|folder| folder.role.as_deref() == Some(roles::DRAFTS));
                if !sending.is_empty()
                    && sends::is_of(
                        &tx,
                        &sending,
                        linked.as_ref().map(|row| row.id),
                        message_id.as_deref().filter(|_| in_drafts),
                    )?
                {
                    // A full sync that starts again skips what is noted there.
                    tx.prepare_cached(
                        "DELETE FROM jmap_full_sync_stored WHERE account_id=?1 AND email_id=?2",
                    )?
                    .execute(params![account_id, remote_id])?;
                    left.push(remote_id);
                    continue;
                }
                // It left Drafts, but nobody got it (#1839).
                if linked.is_none() && nobody_got.contains(&remote_id) {
                    continue;
                }
                // A version of a draft that is about to go: the draft has a
                // newer one, or was deleted here (#1493).
                if linked.is_none()
                    && in_drafts
                    && repo::draft_versions::is_leaving(
                        &tx,
                        account_id,
                        &remote_id,
                        message_id.as_deref().map(|id| (id, date / 1000)),
                    )?
                {
                    continue;
                }
                // The version that an interrupted save of a draft made: the
                // draft here goes on with it, and keeps its text, which is
                // the same or newer.
                if linked.is_none()
                    && in_drafts
                    && let Some(message_id) = message_id.as_deref()
                    && let Some(draft_id) = repo::draft_versions::interrupted_draft(
                        &tx,
                        account_id,
                        message_id,
                        date / 1000,
                    )?
                {
                    repo::draft_versions::link(&tx, draft_id, &remote_id, None, true)?;
                    if let Some(row) = repo::messages::get_row(&tx, draft_id)? {
                        changed_threads.extend(row.thread_id);
                    }
                    continue;
                }
                let existing = match linked {
                    Some(row) => Some(row),
                    None => match message_id.as_deref() {
                        Some(message_id) => repo::messages::jmap_adoption_candidate(
                            &tx,
                            account_id,
                            message_id,
                            &subject,
                            date,
                            size,
                        )?,
                        None => None,
                    },
                };
                if existing.is_none()
                    && (insert_after.is_some_and(|after| date < after)
                        || folder_ids.iter().all(|id| left_out.contains(id)))
                {
                    continue;
                }
                // A full sync that stops midway and starts again skips only
                // what it stored. An older Email that it skips stays wanted,
                // because the mail history can become longer before the next
                // pass.
                if full_sync {
                    tx.prepare_cached(
                        "INSERT OR IGNORE INTO jmap_full_sync_stored(account_id,email_id) VALUES(?1,?2)",
                    )?
                    .execute(params![account_id, remote_id])?;
                }
                let remote_thread = email
                    .thread_id()
                    .ok_or_else(|| {
                        CoreError::Jmap(format!(
                            "Email/get omitted threadId for Email {remote_id}"
                        ))
                    })?
                    .to_owned();
                let thread_id = match repo::threads::by_jmap_id(&tx, account_id, &remote_thread)? {
                    Some(id) => id,
                    None => match existing.as_ref().and_then(|row| row.thread_id) {
                        Some(id) => {
                            tx.prepare_cached(
                                "UPDATE threads SET jmap_id=?2 WHERE id=?1 AND jmap_id IS NULL",
                            )?
                            .execute(params![id, remote_thread])?;
                            id
                        }
                        None => repo::threads::create_jmap(
                            &tx,
                            account_id,
                            &remote_thread,
                            &crate::mime::base_subject(&subject),
                        )?,
                    },
                };
                let keywords = email
                    .keywords()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                let is_read = keywords.iter().any(|value| value == "$seen");
                let is_starred = keywords.iter().any(|value| value == "$flagged");
                let receipt_answered = keywords.iter().any(|value| value == MDN_SENT);
                // Mail in Scheduled has not gone out yet, though the app
                // that scheduled it may take `$draft` away, as Fastmail does.
                let is_draft = keywords.iter().any(|value| value == "$draft")
                    || matches!(
                        primary_folder.role.as_deref(),
                        Some(roles::DRAFTS | roles::SCHEDULED)
                    );
                let is_outgoing = primary_folder.role.as_deref() == Some(roles::SENT);
                let is_automated = automated_email(&email);
                // In the order a reply passes them on: References, then what
                // only In-Reply-To names.
                let mut references = email.references().unwrap_or_default().to_vec();
                let mut seen = references.iter().cloned().collect::<HashSet<_>>();
                for id in email.in_reply_to().unwrap_or_default() {
                    if seen.insert(id.clone()) {
                        references.push(id.clone());
                    }
                }
                let from = addresses(email.from()).into_iter().next();
                let to = addresses(email.to());
                let cc = addresses(email.cc());
                let bcc = addresses(email.bcc());
                let reply_to = addresses(email.reply_to());
                // Servers may keep the body's line breaks in `preview`, which
                // the single-line mail list would stack over the row above.
                let snippet = crate::mime::make_snippet(email.preview().unwrap_or_default());
                let blob_id = Some(
                    email
                        .blob_id()
                        .ok_or_else(|| {
                            CoreError::Jmap(format!(
                                "Email/get omitted blobId for Email {remote_id}"
                            ))
                        })?
                        .to_owned(),
                );
                if let Some(existing) = existing.as_ref()
                    && repo::actions::has_pending_remote_creation(&tx, existing.id)?
                {
                    // A queued autosave/send owns the entire local draft. The
                    // remote object may be the previous autosave; applying it
                    // here would overwrite the user's newest edits immediately
                    // before the queued action serializes them.
                    repo::messages::set_jmap_remote(
                        &tx,
                        existing.id,
                        &remote_id,
                        existing.jmap_blob_id.as_deref(),
                    )?;
                    if let Some(thread_id) = existing.thread_id {
                        changed_threads.insert(thread_id);
                    }
                    continue;
                }
                // Sent or scheduled elsewhere, the Email becomes a message of its
                // own beside a draft that says something else here by now.
                let goes_out = !is_draft
                    || primary_folder.role.as_deref() == Some(roles::SCHEDULED);
                let existing = match existing {
                    Some(row)
                        if same_email
                            && goes_out
                            && kept_as_draft(&tx, &open_drafts, row.id)? =>
                    {
                        changed_threads.extend(row.thread_id);
                        None
                    }
                    existing => existing,
                };
                let inserted = existing.is_none();
                let is_junk = folders.iter().any(|folder| {
                    matches!(folder.role.as_deref(), Some(roles::SPAM) | Some(roles::TRASH))
                });
                if inserted
                    && is_outgoing
                    && settings.collect_outgoing_contacts
                    && date >= outgoing_learning_since
                {
                    let mut harvested_addresses = HashSet::new();
                    for address in to.iter().chain(cc.iter()).chain(bcc.iter()) {
                        let email = address.email.to_ascii_lowercase();
                        if !account_emails.contains(&email) && harvested_addresses.insert(email) {
                            repo::contacts::harvest(&tx, account_id, address, true, date)?;
                        }
                    }
                }
                // The sender of new incoming mail is learned once rules have
                // sorted it, unless they throw it away.
                let learn_sender = if inserted
                    && !is_outgoing
                    && settings.collect_incoming_contacts
                    && date >= incoming_learning_since
                    && !is_junk
                    && !is_automated
                    && let Some(sender) = &from
                    && !crate::mime::robot_sender(&sender.email)
                    && !repo::blocked::is_blocked(&tx, &sender.email.to_ascii_lowercase())?
                {
                    Some(sender.clone())
                } else {
                    None
                };
                let mut pending_keywords = false;
                let local_id;
                // For mail new here that arrived live in the Inbox, whether
                // its notification may play a sound.
                let mut announce = None;

                if let Some(existing) = &existing
                    && same_email
                    && changed_here(&tx, existing.id)?
                {
                    // Its text, subject and recipients are only here (#1632).
                    // An agent's draft whose save failed for good keeps its
                    // text here too.
                    (pending_keywords, _) =
                        repo::actions::jmap_reconciliation_guards(&tx, existing.id)?;
                    folder_ids = with_queued_moves(&tx, existing.id, &folders)?;
                    local_id = existing.id;
                    tx.prepare_cached(
                        "UPDATE messages SET thread_id=?2, folder_id=?3,
                           is_read=CASE WHEN ?6 THEN is_read ELSE ?4 END,
                           is_starred=CASE WHEN ?6 THEN is_starred ELSE ?5 END
                         WHERE id=?1",
                    )?
                    .execute(params![
                        local_id,
                        thread_id,
                        folder_ids.first(),
                        is_read,
                        is_starred,
                        pending_keywords,
                    ])?;
                    changed_threads.extend(existing.thread_id);
                } else if let Some(existing) = existing {
                    (pending_keywords, _) =
                        repo::actions::jmap_reconciliation_guards(&tx, existing.id)?;
                    folder_ids = with_queued_moves(&tx, existing.id, &folders)?;
                    let old_thread_id = existing.thread_id;
                    if existing.jmap_blob_id != blob_id {
                        // These rows describe the previous content; the
                        // attachment listing describes the new blob.
                        tx.prepare_cached("DELETE FROM attachments WHERE message_id=?1")?
                            .execute(params![existing.id])?;
                        if let Some(path) = existing.raw_path {
                            stale_paths.push(path);
                        }
                    }
                    // A changed message offers no code until its new body
                    // arrives: a code comes only from a confirmed sender, and
                    // the server's verdict comes with the body.
                    let verification_code: Option<String> = None;
                    // What was read from the message itself stays, unless the
                    // message is another one now.
                    let own_header = existing.jmap_blob_id == blob_id
                        && repo::text_readings::has_own_header(&tx, existing.id)?;
                    // JMAP messages carry no IMAP UID; an adopted one drops
                    // the UID its earlier copy had in another folder.
                    tx.prepare_cached(
                        "UPDATE messages SET uid=NULL, thread_id=?2, folder_id=?3,
                           message_id=?4, subject=CASE WHEN ?24 THEN subject ELSE ?5 END,
                           from_name=CASE WHEN ?24 THEN from_name ELSE ?6 END, from_addr=?7,
                           to_json=CASE WHEN ?24 THEN to_json ELSE ?8 END,
                           cc_json=CASE WHEN ?24 THEN cc_json ELSE ?9 END, bcc_json=?10, date=?11, internal_date=?11,
                           is_read=CASE WHEN ?21 THEN is_read ELSE ?12 END,
                           is_starred=CASE WHEN ?21 THEN is_starred ELSE ?13 END,
                           is_draft=?14, is_outgoing=?15, is_automated=?16,
                           has_attachments=CASE WHEN jmap_blob_id IS ?20
                               AND (jmap_attachments_blob_id IS ?20 OR body_state='cached')
                               THEN has_attachments ELSE ?17 END,
                           size=?18, snippet=?19, jmap_blob_id=?20,
                           verification_code=CASE WHEN jmap_blob_id IS NOT ?20 THEN ?22 ELSE verification_code END,
                           body_state=CASE WHEN jmap_blob_id IS NOT ?20 THEN 'none' ELSE body_state END,
                           raw_path=CASE WHEN jmap_blob_id IS NOT ?20 THEN NULL ELSE raw_path END,
                           reply_to=?23
                         WHERE id=?1",
                    )?
                    .execute(params![
                        existing.id,
                        thread_id,
                        folder_ids.first(),
                        message_id,
                        subject,
                        from.as_ref().and_then(|value| value.name.clone()),
                        from.as_ref().map(|value| value.email.clone()),
                        serde_json::to_string(&to)?,
                        serde_json::to_string(&cc)?,
                        serde_json::to_string(&bcc)?,
                        date,
                        is_read as i64,
                        is_starred as i64,
                        is_draft as i64,
                        is_outgoing as i64,
                        is_automated as i64,
                        email.has_attachment() as i64,
                        size,
                        snippet,
                        blob_id,
                        pending_keywords as i64,
                        verification_code,
                        repo::messages::addresses_or_null(&reply_to)?,
                        own_header,
                    ])?;
                    local_id = existing.id;
                    repo::messages::set_jmap_remote(
                        &tx,
                        local_id,
                        &remote_id,
                        blob_id.as_deref(),
                    )?;
                    // The server dates an agent's draft by its upload. Another
                    // app that changes it writes a new Email.
                    if same_email && is_draft {
                        repo::agent_drafts::redate(&tx, local_id)?;
                    }
                    // Another device sent or declined the read receipt.
                    if receipt_answered {
                        repo::messages::mark_receipt_handled(&tx, local_id)?;
                    }
                    if let Some(old_thread_id) = old_thread_id
                        && old_thread_id != thread_id
                    {
                        changed_threads.insert(old_thread_id);
                    }
                    tx.prepare_cached("DELETE FROM message_refs WHERE message_id=?1")?
                        .execute(params![local_id])?;
                    repo::messages::insert_references(&tx, local_id, &references)?;
                } else {
                    let from_email = from
                        .as_ref()
                        .map(|sender| sender.email.to_ascii_lowercase())
                        .unwrap_or_default();
                    let (receipt_to, receipt_confirm) = receipt_request(&email);
                    let new = NewMessage {
                        account_id,
                        folder_id: primary_folder.id,
                        uid: None,
                        message_id,
                        gm_msgid: None,
                        gm_thrid: None,
                        subject,
                        from,
                        to,
                        cc,
                        bcc,
                        reply_to,
                        date,
                        internal_date: Some(date),
                        is_read,
                        is_starred,
                        is_draft,
                        is_outgoing,
                        is_automated,
                        has_attachments: email.has_attachment(),
                        size: Some(size),
                        snippet,
                        references,
                        list_unsubscribe: None,
                        list_unsubscribe_post: None,
                        list_id: header_text(&email, "List-Id").and_then(crate::mime::list_id),
                        list_post: None,
                        sender_addr: None,
                        sender_verification: crate::models::SenderVerification::None,
                        receipt_to,
                        receipt_confirm,
                        receipt_handled: receipt_answered,
                        importance: crate::mime::importance(
                            header_text(&email, "Importance"),
                            header_text(&email, "X-Priority"),
                            header_text(&email, "X-MSMail-Priority"),
                            header_text(&email, "Priority"),
                        ),
                    };
                    local_id = repo::messages::insert(&tx, &new, thread_id)?;
                    repo::messages::set_jmap_remote(
                        &tx,
                        local_id,
                        &remote_id,
                        blob_id.as_deref(),
                    )?;
                    // Mail the server received after this worker started, in
                    // the Inbox, is new; what a sync catches up on isn't.
                    let in_inbox = folders
                        .iter()
                        .any(|folder| folder.role.as_deref() == Some(roles::INBOX));
                    if in_inbox
                        && !is_draft
                        && crate::sync::ingest::arrival_eligible(
                            date >= live_since,
                            is_read,
                            is_outgoing,
                            date,
                            now_ms(),
                        )
                    {
                        announce = Some(crate::sync::ingest::chime_worthy(is_automated, &from_email));
                    }
                }
                repo::gmail::set_message_folders(&tx, local_id, &folder_ids)?;
                if !pending_keywords {
                    repo::labels::reconcile_keywords(&tx, local_id, &keywords)?;
                }
                repo::search::index_message(&tx, local_id)?;
                // Mail from a blocked sender goes to Spam as it arrives, once
                // its mailboxes are in place.
                let turned_away = inserted && crate::turn_away(&tx, local_id)?;
                // Then rules sort new mail. What they file away or mark read
                // stays silent.
                let arrived = rules.is_some()
                    && inserted
                    && !turned_away
                    && (!full_sync || caught_up_at.is_some_and(|at| date >= at));
                let sorted = if arrived {
                    sorter.arrived(
                        &tx,
                        local_id,
                        crate::rules::Arrival {
                            headers: Some(rule_header_values(
                                &email,
                                rules.as_deref().unwrap_or_default(),
                            )),
                            text: None,
                            attachments_known: true,
                            keywords,
                        },
                    )?
                } else {
                    if !pending_keywords {
                        crate::ignored_mail::note_keywords(&tx, local_id, &keywords, !full_sync)?;
                    }
                    if inserted {
                        crate::ignored_mail::found(&tx, local_id)?;
                    }
                    Default::default()
                };
                if !sorted.unwanted
                    && let Some(sender) = &learn_sender
                {
                    repo::contacts::harvest(&tx, account_id, sender, false, date)?;
                }
                // Rules that wait for the body hold the notification back
                // until they are done.
                if sorted.waiting {
                    if let Some(audible) = announce
                        && !turned_away
                        && !sorted.ignored
                    {
                        crate::rules::hold(&tx, local_id, audible)?;
                    }
                    waiting.push(local_id);
                } else if let Some(audible) = announce
                    && !turned_away
                    && !sorted.silent()
                    && !notified_threads.contains(&thread_id)
                {
                    repo::notifications::enqueue(&tx, local_id, audible)?;
                    notified_threads.push(thread_id);
                }
                changed_threads.insert(thread_id);
            }

            for thread_id in &changed_threads {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            tx.commit()?;
            Ok((
                changed_threads.into_iter().collect::<Vec<_>>(),
                notified_threads,
                stale_paths,
                waiting,
                left,
            ))
        })
        .await?;
    ctx.jmap_sends.leave(left);
    publish_changes(ctx, thread_ids, stale_paths).await;
    if !notified_threads.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: notified_threads,
        });
    }
    Ok(waiting)
}

/// Fetch over `c`, now, the bodies new mail's rules wait for (#238), as
/// Thunderbird downloads new mail's bodies when its filters need them.
/// Storing a body goes on with its rules; one that fails waits for the rules
/// to settle without it.
async fn fetch_waiting_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    waiting: Vec<i64>,
) {
    for message_id in waiting {
        let connection = BodyConnection::Shared(c);
        if let Err(error) =
            fetch_body_over(ctx, config, connection, message_id, BodyFetch::Open).await
        {
            tracing::warn!(account_id = config.id, message_id, %error, "receive: a body for rules failed");
        }
    }
}

/// Applies remote deletions and full-sync reconciliation before checkpointing.
/// Waiting for every header page keeps surviving threads and their snoozes alive.
/// `listed` is the sends that had ended when the listing of `remote_ids` began:
/// it can lack what was sent since, which stays for the next pass.
///
/// If the account's mail history changed while the pass ran, the pass stores no
/// checkpoint. The next pass is then a full sync for the new history, and it
/// doesn't fetch again what an unfinished full sync stored.
async fn finish_email_sync(
    ctx: &SyncCtx,
    config: &AccountConfig,
    (remote_ids, listed): (HashSet<String>, u64),
    destroyed: Vec<String>,
    state: String,
    full: bool,
) -> Result<()> {
    let account_id = config.id;
    let mail_history = config.settings.mail_history;
    let cutoff = mail_history.cutoff_ms_at(now_ms());
    let unsynced = config.settings.unsynced_folders.clone();
    let sends = ctx.jmap_sends.clone();
    let open_drafts = ctx.open_drafts.clone();
    let (thread_ids, stale_paths, left, stands) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed_threads = HashSet::new();
            let mut stale_paths = Vec::new();
            let mut left = Vec::new();
            delete_destroyed(
                &tx,
                &open_drafts,
                account_id,
                destroyed,
                &mut changed_threads,
                &mut stale_paths,
            )?;
            if full {
                // Mail only in the folders this device leaves out keeps what
                // it has, as the full sync didn't list it (#253).
                let left_out = repo::folders::left_out(&tx, account_id, &unsynced)?
                    .into_iter()
                    .map(|folder| folder.id)
                    .collect::<Vec<_>>();
                let kept = repo::messages::only_in_folders(&tx, account_id, &left_out)?;
                let sending = sends.under_way(&tx, account_id, listed)?;
                let mut stmt = tx.prepare(
                    "SELECT id,thread_id,raw_path,jmap_id,date FROM messages
                     WHERE account_id=?1 AND jmap_id IS NOT NULL",
                )?;
                let rows = stmt
                    .query_map(params![account_id], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                for (id, thread_id, path, remote_id, date) in rows {
                    if !remote_ids.contains(&remote_id)
                        && cutoff.is_none_or(|cutoff| date >= cutoff)
                        && !kept.contains(&id)
                        && !repo::actions::has_pending_remote_creation(&tx, id)?
                    {
                        if sending.contains(&id) {
                            left.push(remote_id);
                            continue;
                        }
                        if let Some(thread_id) = thread_id {
                            changed_threads.insert(thread_id);
                        }
                        if kept_as_draft(&tx, &open_drafts, id)? {
                            continue;
                        }
                        if let Some(path) = path {
                            stale_paths.push(path);
                        }
                        repo::messages::delete(&tx, id)?;
                    }
                }
                // Mail an earlier server or protocol of the account left here
                // had this full sync to be matched with its copy on this
                // server. What wasn't matched is not on the account's server.
                for leftover in repo::messages::jmap_leftovers(&tx, account_id)? {
                    tx.execute(
                        "UPDATE pending_actions SET state='cancelled', finished_at=?2,
                           last_error='the message is not on the account''s server'
                         WHERE message_id=?1 AND state IN ('pending','inflight')",
                        params![leftover.id, now_ms()],
                    )?;
                    changed_threads.extend(leftover.thread_id);
                    stale_paths.extend(leftover.raw_path);
                    repo::messages::delete(&tx, leftover.id)?;
                }
                // Everything an earlier server or protocol left has now been
                // matched with its copy here or removed.
                tx.execute(
                    "UPDATE messages SET relink_pending=0 WHERE account_id=?1 AND relink_pending=1",
                    params![account_id],
                )?;
                changed_threads.extend(repo::folders::drop_jmap_leftovers(&tx, account_id)?);
            }
            for thread_id in &changed_threads {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            if repo::accounts::get_config(&tx, account_id)?
                .is_some_and(|stored| stored.settings.mail_history == mail_history)
            {
                tx.execute(
                    "INSERT INTO jmap_sync_state(account_id,email_state,last_full_sync)
                     VALUES(?1,?2,CASE WHEN ?3 THEN ?4 ELSE NULL END)
                     ON CONFLICT(account_id) DO UPDATE SET email_state=excluded.email_state,
                       last_full_sync=CASE WHEN ?3 THEN ?4 ELSE jmap_sync_state.last_full_sync END,
                       full_sync_state=NULL",
                    params![account_id, state, full as i64, now_ms()],
                )?;
                tx.execute(
                    "DELETE FROM jmap_full_sync_stored WHERE account_id=?1",
                    params![account_id],
                )?;
            }
            tx.commit()?;
            let changed_threads = changed_threads.into_iter().collect::<Vec<_>>();
            // Without a checkpoint the next pass has to do this one's work.
            let stands = conn
                .query_row(
                    "SELECT email_state IS ?2 AND full_sync_state IS NULL
                     FROM jmap_sync_state WHERE account_id=?1",
                    params![account_id, state],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(false);
            Ok((changed_threads, stale_paths, left, stands))
        })
        .await?;
    ctx.jmap_sends.leave(left);
    if !stands {
        ctx.jmap_sends.pass_again();
    }
    publish_changes(ctx, thread_ids, stale_paths).await;
    Ok(())
}

/// Whether the message is a draft that was changed here since its last version
/// on the server, as its save failed or couldn't be queued.
fn changed_here(conn: &rusqlite::Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT is_draft = 1 AND body_state = 'cached' AND internal_date IS NOT date
             FROM messages WHERE id = ?1",
        )?
        .query_row([id], |row| row.get(0))?)
}

/// Whether the message, whose Email is gone or went out, stays as a draft that
/// is only here (see [`changed_here`]). For one that goes, `open_drafts` keeps the
/// Message-ID while someone has it open.
fn kept_as_draft(
    tx: &rusqlite::Transaction<'_>,
    open_drafts: &OpenDrafts,
    id: i64,
) -> Result<bool> {
    let changed = changed_here(tx, id)?;
    if changed {
        repo::messages::forget_jmap_remote(tx, id)?;
    } else if open_drafts.is_open(id) {
        let row = repo::messages::get_row(tx, id)?;
        open_drafts.note_gone(id, row.and_then(|row| row.message_id));
    }
    Ok(changed)
}

/// Removes the messages of `destroyed`, by their Email ids, which the server
/// no longer has, but those still waiting to be created there.
fn delete_destroyed(
    tx: &rusqlite::Transaction<'_>,
    open_drafts: &OpenDrafts,
    account_id: i64,
    destroyed: Vec<String>,
    changed_threads: &mut HashSet<i64>,
    stale_paths: &mut Vec<String>,
) -> Result<()> {
    for remote_id in destroyed {
        if let Some(row) = repo::messages::by_jmap_id(tx, account_id, &remote_id)?
            && !repo::actions::has_pending_remote_creation(tx, row.id)?
        {
            if let Some(thread_id) = row.thread_id {
                changed_threads.insert(thread_id);
            }
            if kept_as_draft(tx, open_drafts, row.id)? {
                continue;
            }
            if let Some(path) = row.raw_path {
                stale_paths.push(path);
            }
            repo::messages::delete(tx, row.id)?;
        }
    }
    Ok(())
}

async fn publish_changes(ctx: &SyncCtx, thread_ids: Vec<i64>, stale_paths: Vec<String>) {
    for path in stale_paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
}

/// Lists the attachments of the newest messages still waiting for it, as many
/// as one request covers, so Files can show them without downloading the
/// messages or changing $seen. Returns whether a request was made; the next
/// call finds out whether more messages wait.
///
/// Header sync leaves `attachments` out because Stalwart can only answer it by
/// reading each message in full. Here the reads are bounded per request by
/// `budget`, which halves whenever the server doesn't answer in time, and
/// never hold back mail sync.
async fn list_attachments(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    budget: &mut i64,
) -> Result<bool> {
    let account_id = config.id;
    let limit = max_objects_in_get(c).min(ATTACHMENT_LISTING_EMAILS);
    // Nor for mail only in folders this device leaves out (#253).
    let skip = left_out_ids(ctx, config).await?;
    let queue = ctx
        .db
        .read(move |conn| {
            repo::messages::jmap_attachment_listing_queue(conn, account_id, limit as i64, &skip)
        })
        .await?;
    let mut count = queue.len();
    loop {
        let (batch, bytes) = budgeted(&queue, count, *budget);
        if batch.is_empty() {
            return Ok(false);
        }
        match request_attachments(c, &batch).await {
            Ok(listed) => {
                store_attachments(ctx, batch, listed).await?;
                return Ok(true);
            }
            Err(error) if client::is_timeout(&error) && batch.len() > 1 => {
                // Halving the count too guarantees progress when sizes are
                // unknown.
                count = batch.len() / 2;
                *budget = (bytes / 2).max(1);
                tracing::debug!(
                    account_id,
                    budget = *budget,
                    "JMAP attachment listing timed out; asking for fewer"
                );
            }
            Err(error) if client::is_timeout(&error) => {
                // The server can't read this one message in time. Rather than
                // retrying it forever, Files leaves it out until the message
                // is opened, which lists its attachments from the download.
                tracing::warn!(
                    account_id,
                    size = bytes,
                    "JMAP attachment listing of one message timed out; skipping it"
                );
                store_attachments(ctx, batch, Vec::new()).await?;
                return Ok(true);
            }
            Err(error) => return Err(client::map_error(error)),
        }
    }
}

/// The first `count` messages of `queue` that `budget` message bytes cover,
/// or the first alone when it's larger, and how many bytes they are.
fn budgeted(
    queue: &[repo::messages::JmapQueued],
    count: usize,
    budget: i64,
) -> (Vec<repo::messages::JmapQueued>, i64) {
    let mut bytes = 0_i64;
    let mut batch = Vec::new();
    for message in queue.iter().take(count) {
        let size = message.size.max(0);
        if !batch.is_empty() && bytes.saturating_add(size) > budget {
            break;
        }
        bytes = bytes.saturating_add(size);
        batch.push(message.clone());
    }
    (batch, bytes)
}

async fn request_attachments(
    c: &ConnectedClient,
    batch: &[repo::messages::JmapQueued],
) -> jmap_client::Result<Vec<Email>> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids(batch.iter().map(|message| message.remote_id.clone()))
        .properties([
            EmailProperty::Id,
            EmailProperty::BlobId,
            EmailProperty::Attachments,
        ])
        .arguments()
        .body_properties([
            BodyProperty::PartId,
            BodyProperty::BlobId,
            BodyProperty::Size,
            BodyProperty::Name,
            BodyProperty::Type,
            BodyProperty::Disposition,
            BodyProperty::Cid,
        ]);
    let mut response: EmailGetResponse = c.send_single(request).await?;
    Ok(response.take_list())
}

/// Stores what the server listed for `batch` and marks every message in it as
/// listed for its blob. Messages the server didn't list as they are here are
/// left to header sync, which queues them again if their blob changes.
async fn store_attachments(
    ctx: &SyncCtx,
    batch: Vec<repo::messages::JmapQueued>,
    listed: Vec<Email>,
) -> Result<()> {
    let thread_ids = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed_threads = HashSet::new();
            let mut recount = HashSet::new();
            for message in &batch {
                let current = tx
                    .query_row(
                        "SELECT thread_id, body_state FROM messages
                         WHERE id=?1 AND jmap_id=?2 AND jmap_blob_id=?3",
                        params![message.message_id, message.remote_id, message.blob_id],
                        |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?;
                // A message that changed meanwhile comes back through the
                // queue with its new blob.
                let Some((thread_id, body_state)) = current else {
                    continue;
                };
                // Missing here or holding another blob on the server: header
                // sync reconciles the message, which queues it again if needed.
                // MIME-derived rows of a cached body stay authoritative.
                if let Some(email) = listed.iter().find(|email| {
                    email.id() == Some(message.remote_id.as_str())
                        && email.blob_id() == Some(message.blob_id.as_str())
                }) && body_state != "cached"
                {
                    persist_attachment_parts(
                        &tx,
                        message.message_id,
                        email.attachments().unwrap_or_default(),
                    )?;
                    // The files listed decide the paperclip, by the rule
                    // the other protocols follow: RFC 8621 lets a server
                    // count the images a body shows in hasAttachment or not.
                    if repo::messages::set_has_attachments_from_rows(&tx, message.message_id)? {
                        recount.extend(thread_id);
                    }
                    changed_threads.extend(thread_id);
                }
                tx.execute(
                    "UPDATE messages SET jmap_attachments_blob_id=?2 WHERE id=?1",
                    params![message.message_id, message.blob_id],
                )?;
            }
            for thread_id in recount {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok(changed_threads.into_iter().collect::<Vec<_>>())
        })
        .await?;
    publish_changes(ctx, thread_ids, Vec::new()).await;
    Ok(())
}

fn max_objects_in_get(c: &ConnectedClient) -> usize {
    c.client
        .session()
        .core_capabilities()
        .map(|v| v.max_objects_in_get().clamp(1, 1000))
        .unwrap_or(256)
}

fn persist_attachment_parts(
    db: &rusqlite::Connection,
    message: i64,
    parts: &[jmap_client::email::EmailBodyPart],
) -> Result<()> {
    let mut retained = Vec::new();
    for part in parts {
        let Some(blob) = part.blob_id() else {
            continue;
        };
        let Some(part_id) = part.part_id() else {
            continue;
        };
        // Shown in the message or as a file, as a MIME part read here is.
        let is_inline =
            crate::mime::part_is_inline(part.content_disposition(), part.content_id().is_some());
        let existing: Option<i64> = db
            .query_row(
                "SELECT id FROM attachments WHERE message_id=?1 AND part_id=?2 AND jmap_blob_id=?3",
                params![message, part_id, blob],
                |r| r.get(0),
            )
            .optional()?;
        let id = if let Some(id) = existing {
            // Listed before embedded parts without a disposition counted as
            // shown in the message.
            db.execute(
                "UPDATE attachments SET is_inline=?2 WHERE id=?1",
                params![id, is_inline],
            )?;
            id
        } else {
            db.execute("INSERT INTO attachments(message_id,part_id,filename,mime_type,size,content_id,is_inline,jmap_blob_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![message,part_id,part.name(),part.content_type(),part.size() as i64,part.content_id(),is_inline,blob])?;
            db.last_insert_rowid()
        };
        retained.push(id);
    }
    let old = {
        // The files inside an attachment go with it.
        let mut q =
            db.prepare("SELECT id FROM attachments WHERE message_id=?1 AND parent_id IS NULL")?;
        q.query_map([message], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in old {
        if !retained.contains(&id) {
            db.execute("DELETE FROM attachments WHERE id=?1", [id])?;
        }
    }
    Ok(())
}

/// Downloads the bodies of the newest messages still without one, as many as
/// one request covers, when the account downloads them ahead of time (#253).
/// Returns whether a request was made; the next call finds out whether more
/// messages wait.
///
/// The text comes as the server reads it out of each message (RFC 8621
/// section 4.2's body values), without the attachments, which download when
/// they're opened, or ahead of time too when the account downloads
/// everything (see [`crate::prefetch`]). Like attachment listing, the reads
/// are bounded per request by `budget`, which halves whenever the server
/// doesn't answer in time.
async fn download_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    budget: &mut i64,
    bulk_writes: &mut Option<BulkWrites>,
) -> Result<bool> {
    if config.settings.download == DownloadPolicy::Headers || ctx.metered.downloads_wait() {
        return Ok(false);
    }
    let account_id = config.id;
    let since = config.settings.mail_history.cutoff_ms_at(now_ms());
    let limit = max_objects_in_get(c).min(BODY_DOWNLOAD_EMAILS);
    // Nor for mail only in folders this device leaves out (#253).
    let skip = left_out_ids(ctx, config).await?;
    let queue = ctx
        .db
        .read(move |conn| {
            repo::messages::jmap_body_download_queue(conn, account_id, since, limit as i64, &skip)
        })
        .await?;
    // More follow.
    if queue.len() == limit {
        bulk_writes.get_or_insert_with(|| ctx.db.bulk_writes());
    }
    let mut count = queue.len();
    loop {
        let (batch, bytes) = budgeted(&queue, count, *budget);
        if batch.is_empty() {
            return Ok(false);
        }
        match request_bodies(c, &batch).await {
            Ok(emails) => {
                if bulk_writes.is_some() {
                    ctx.db.bulk_turn().await;
                }
                store_bodies(ctx, config, c, batch, emails).await?;
                return Ok(true);
            }
            Err(error) if client::is_timeout(&error) && batch.len() > 1 => {
                count = batch.len() / 2;
                *budget = (bytes / 2).max(1);
                tracing::debug!(
                    account_id,
                    budget = *budget,
                    "JMAP body download timed out; asking for fewer"
                );
            }
            Err(error) if client::is_timeout(&error) => {
                // The server can't read this one message in time. It waits as
                // a body that failed does, and comes when it's opened.
                tracing::warn!(
                    account_id,
                    size = bytes,
                    "JMAP body download of one message timed out; it waits"
                );
                let failed = batch
                    .iter()
                    .map(|message| {
                        (
                            message.message_id,
                            "the server didn't answer in time".into(),
                        )
                    })
                    .collect();
                crate::sync::engine::record_content_failure_details(ctx, failed).await?;
                return Ok(true);
            }
            Err(error) => return Err(client::map_error(error)),
        }
    }
}

async fn request_bodies(
    c: &ConnectedClient,
    batch: &[repo::messages::JmapQueued],
) -> jmap_client::Result<Vec<Email>> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids(batch.iter().map(|message| message.remote_id.clone()))
        .properties(
            [
                EmailProperty::Id,
                EmailProperty::BlobId,
                EmailProperty::TextBody,
                EmailProperty::HtmlBody,
                EmailProperty::Attachments,
                EmailProperty::BodyValues,
            ]
            .into_iter()
            .chain(BODY_HEADERS.map(|name| EmailProperty::Header(Header::as_raw(name, true)))),
        )
        .arguments()
        .body_properties([
            BodyProperty::PartId,
            BodyProperty::BlobId,
            BodyProperty::Size,
            BodyProperty::Name,
            BodyProperty::Type,
            BodyProperty::Disposition,
            BodyProperty::Cid,
            // A part's type comes without its parameters (RFC 8621 section
            // 4.1.4), and format=flowed is one of them.
            BodyProperty::Header(content_type_header()),
        ])
        .fetch_text_body_values(true)
        .fetch_html_body_values(true)
        .max_body_value_bytes(MAX_BODY_VALUE_BYTES);
    let mut response: EmailGetResponse = c.send_single(request).await?;
    Ok(response.take_list())
}

/// A body downloaded ahead of time, as the whole message would give it.
struct DownloadedBody {
    message_id: i64,
    remote_id: String,
    blob_id: String,
    text: Option<String>,
    html: Option<String>,
    snippet: String,
    headers: Option<crate::mime::ParsedHeaders>,
    attachments: Vec<jmap_client::email::EmailBodyPart>,
    calendar_parts: Vec<String>,
    /// A repair of its text encoding may show it another way.
    repairable: bool,
    /// The server lost letters of it, which the message itself says. It's
    /// read once the message is opened.
    read_again: bool,
}

/// Keeps what the server sent for `batch`. A message whose text didn't all
/// come, a small read receipt, whose report part is no text, and a message
/// that carries one its body shows download whole instead, as when they're
/// opened. One the server didn't send as it is here waits as a body that
/// failed does, while header sync catches up with it.
///
/// Where the server lost letters in decoding a text, that part's own bytes
/// say them (RFC 8621, section 4.1.4), and for a subject or a sender the
/// message itself. Only new mail is read so at once, and only up to the size
/// that downloads ahead of time: a first sync doesn't fetch each such message
/// twice.
async fn store_bodies(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    batch: Vec<repo::messages::JmapQueued>,
    emails: Vec<Email>,
) -> Result<()> {
    let mut bodies = Vec::new();
    let mut whole = Vec::new();
    let mut failed = Vec::new();
    let ids: Vec<i64> = batch.iter().map(|message| message.message_id).collect();
    let mut known: HashMap<i64, _> = ctx
        .db
        .read(move |conn| {
            let since = now_ms() - crate::sync::ingest::CHIME_RECENT_MS;
            ids.into_iter()
                .map(|id| {
                    let text = repo::text_readings::server_text(conn, id, since)?;
                    let country = repo::messages::sender_country(conn, id)?;
                    Ok((id, (text, country)))
                })
                .collect()
        })
        .await?;
    for message in batch {
        let (known, country) = known.remove(&message.message_id).unwrap_or_default();
        let small = message.size <= DownloadPolicy::LARGEST_ATTACHMENT;
        let Some(email) = emails
            .iter()
            .find(|email| email.id() == Some(message.remote_id.as_str()))
        else {
            failed.push((message.message_id, "the server didn't send it".into()));
            continue;
        };
        if email.blob_id() != Some(message.blob_id.as_str()) {
            failed.push((message.message_id, "it changed on the server".into()));
            continue;
        }
        let attachments = email.attachments().unwrap_or_default();
        let receipt = attachments.iter().any(|part| {
            part.content_type()
                .is_some_and(crate::mime::is_disposition_report_part)
        });
        // A message carrying another, which its body shows sent as an
        // attachment or not, downloads whole too (#455, #257): body values
        // leave out the messages inside (RFC 8621 section 4.1.4).
        let shows_message = attachments.iter().any(|part| {
            part.content_type()
                .is_some_and(crate::mime::is_message_type)
        });
        let text = if shows_message
            || known.repaired
            || known.broken_header && known.new && small
            || receipt
                && u64::try_from(message.size)
                    .is_ok_and(|size| size <= crate::sync::engine::WHOLE_RECEIPT_LIMIT)
        {
            None
        } else {
            let mut own = HashMap::new();
            if known.new && small {
                for part in broken_text_parts(email) {
                    let Some((id, blob)) = part.part_id().zip(part.blob_id()) else {
                        continue;
                    };
                    match download_ahead(c, blob).await {
                        Ok(bytes) => {
                            own.extend(
                                own_text(part, &bytes, country.as_deref())
                                    .map(|text| (id.to_owned(), text)),
                            );
                        }
                        Err(error) => {
                            tracing::debug!(message_id = message.message_id, %error, "a text the server lost letters of stays as it gave it");
                        }
                    }
                }
            }
            body_text(email, &own)
        };
        let Some(BodyText {
            text,
            html,
            repairable,
            lost,
        }) = text
        else {
            whole.push(message.message_id);
            continue;
        };
        // Invitations and calendar files are read from their parts, each its
        // own blob. The parts of a message this one carries aren't among
        // them (RFC 8621 section 4.1.4).
        let mut calendars = crate::mime::Calendars::default();
        let mut calendars_failed = None;
        for (part, calendar) in attachments.iter().filter_map(|part| {
            let calendar =
                crate::mime::calendar_part(part.content_type().unwrap_or_default(), part.name())?;
            calendar
                .reads(part.size() as u64)
                .then_some((part, calendar))
        }) {
            let Some(blob) = part.blob_id() else {
                continue;
            };
            match download_ahead(c, blob).await {
                Ok(bytes) => calendars.add(calendar, String::from_utf8_lossy(&bytes).into_owned()),
                Err(error) => {
                    calendars_failed = Some(error);
                    break;
                }
            }
        }
        let calendar_parts = calendars.into_vec();
        if let Some(error) = calendars_failed {
            failed.push((message.message_id, error.to_string()));
            continue;
        }
        let snippet = crate::mime::make_body_snippet(text.as_deref(), html.as_deref());
        let headers = raw_header_block(email, &BODY_HEADERS)
            .and_then(|block| crate::mime::parse_header_block(block.as_bytes()).ok());
        bodies.push(DownloadedBody {
            message_id: message.message_id,
            remote_id: message.remote_id,
            blob_id: message.blob_id,
            text,
            html,
            snippet,
            headers,
            attachments: attachments.to_vec(),
            calendar_parts,
            repairable,
            read_again: small && (lost || known.broken_header),
        });
    }
    persist_bodies(ctx, config.id, bodies).await?;
    // Whatever downloads here comes ahead of time, so the account's sync has
    // to get on with other work in time.
    for message_id in whole {
        let connection = BodyConnection::Shared(c);
        if let Err(error) =
            fetch_body_over(ctx, config, connection, message_id, BodyFetch::Background).await
        {
            failed.push((message_id, error.to_string()));
        }
    }
    crate::sync::engine::record_content_failure_details(ctx, failed).await
}

/// A body part's Content-Type field, as it is written.
fn content_type_header() -> Header {
    Header::as_raw("Content-Type", false)
}

/// The format of a text/plain part, from the Content-Type field
/// [`content_type_header`] asks for.
fn part_format(part: &jmap_client::email::EmailBodyPart) -> crate::mime::flowed::Format {
    match part.header(&content_type_header()) {
        Some(HeaderValue::AsText(value)) => crate::mime::flowed::Format::of_header(value),
        _ => crate::mime::flowed::Format::Fixed,
    }
}

/// The text parts of an email that its server lost letters of.
fn broken_text_parts(email: &Email) -> Vec<&jmap_client::email::EmailBodyPart> {
    let mut parts: Vec<&jmap_client::email::EmailBodyPart> = Vec::new();
    let text = email.text_body().unwrap_or_default().iter();
    for part in text.chain(email.html_body().unwrap_or_default()) {
        let broken = matches!(part.content_type(), Some("text/plain" | "text/html"))
            && part
                .part_id()
                .and_then(|id| email.body_value(id))
                .is_some_and(lost_letters);
        if broken && !parts.iter().any(|seen| seen.part_id() == part.part_id()) {
            parts.push(part);
        }
    }
    parts
}

/// Whether the server couldn't decode all of a text. It says so, or leaves
/// the replacement character in place of what it couldn't (RFC 8621, section
/// 4.1.4).
fn lost_letters(value: &jmap_client::email::EmailBodyValue) -> bool {
    value.is_encoding_problem() || value.value().contains(char::REPLACEMENT_CHARACTER)
}

/// The text of a part from its own bytes, which come without its transfer
/// encoding.
fn own_text(
    part: &jmap_client::email::EmailBodyPart,
    bytes: &[u8],
    country: Option<&str>,
) -> Option<crate::mime::DecodedTextSection> {
    let content_type = match part.header(&content_type_header()) {
        Some(HeaderValue::AsText(value)) => value.trim().to_owned(),
        _ => part.content_type().unwrap_or("text/plain").to_owned(),
    };
    let html = part.content_type() == Some("text/html");
    let header = format!("Content-Type: {content_type}\r\nContent-Transfer-Encoding: 8bit\r\n\r\n");
    crate::mime::decode_part_text(html, header.as_bytes(), bytes, country).ok()
}

/// What [`body_text`] reads.
struct BodyText {
    text: Option<String>,
    html: Option<String>,
    /// A repair of its encoding may show it another way.
    repairable: bool,
    /// The server lost letters of it.
    lost: bool,
}

/// An email's text as its body parts give it, plain and sanitized HTML, each
/// part joined as IMAP's background download joins them; None when a text
/// part didn't come whole. A format=flowed part's paragraphs are each back
/// on one line (RFC 3676), and an email without a plain part reads as its
/// HTML. `own` holds the parts read from their own bytes, by part id.
fn body_text(
    email: &Email,
    own: &HashMap<String, crate::mime::DecodedTextSection>,
) -> Option<BodyText> {
    let mut seen = HashSet::new();
    let mut plain = Vec::new();
    let mut html = Vec::new();
    let (mut repairable, mut lost) = (false, false);
    let parts = email.text_body().unwrap_or_default();
    for part in parts.iter().chain(email.html_body().unwrap_or_default()) {
        let Some(part_id) = part.part_id() else {
            continue;
        };
        // Images, audio and video show as the message's attachments.
        let is_html = match part.content_type() {
            Some(value) if value.eq_ignore_ascii_case("text/plain") => false,
            Some(value) if value.eq_ignore_ascii_case("text/html") => true,
            _ => continue,
        };
        if !seen.insert(part_id) {
            continue;
        }
        let value = email.body_value(part_id)?;
        if value.is_truncated() {
            return None;
        }
        if let Some(section) = own.get(part_id) {
            repairable |= section.repaired.is_some();
            let texts = if is_html { &mut html } else { &mut plain };
            texts.push(section.content.clone());
            continue;
        }
        let broken = lost_letters(value);
        lost |= broken;
        repairable |= broken || crate::mime::may_be_misread(value.value(), part_charset(part));
        if is_html {
            html.push(crate::mime::sanitize_html(value.value()));
        } else {
            plain.push(part_format(part).read(value.value()).into_owned());
        }
    }
    let html = (!html.is_empty()).then(|| html.join("\n"));
    let plain = (!plain.is_empty())
        .then(|| plain.join("\n\n"))
        .or_else(|| html.as_deref().map(crate::mime::html_to_text));
    Some(BodyText {
        text: plain,
        html,
        repairable,
        lost,
    })
}

/// The encoding a body part names, from the Content-Type field
/// [`content_type_header`] asks for.
fn part_charset(part: &jmap_client::email::EmailBodyPart) -> Option<&str> {
    let Some(HeaderValue::AsText(value)) = part.header(&content_type_header()) else {
        return None;
    };
    value.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['\'', '"']))
    })
}

/// Stores downloaded bodies whose messages still wait for them, as a
/// message opened from the server is stored, but without its raw file.
async fn persist_bodies(ctx: &SyncCtx, account_id: i64, bodies: Vec<DownloadedBody>) -> Result<()> {
    if bodies.is_empty() {
        return Ok(());
    }
    let (thread_ids, fresh, calendar_events) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut thread_ids = Vec::new();
            let mut fresh = Vec::new();
            let mut calendar_events = Vec::new();
            for body in bodies {
                // Changed or opened meanwhile: header sync or the open has it.
                let current = tx
                    .query_row(
                        "SELECT thread_id FROM messages
                         WHERE id=?1 AND jmap_id=?2 AND jmap_blob_id=?3 AND body_state='none'",
                        params![body.message_id, body.remote_id, body.blob_id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?;
                let Some(thread_id) = current else {
                    continue;
                };
                let message_id = body.message_id;
                persist_attachment_parts(&tx, message_id, &body.attachments)?;
                tx.execute(
                    "UPDATE messages SET jmap_attachments_blob_id=?2 WHERE id=?1",
                    params![message_id, body.blob_id],
                )?;
                // First, as a code in the body is offered only from a
                // confirmed sender.
                if let Some(headers) = &body.headers {
                    let verification =
                        repo::messages::vouched_for_message(&tx, message_id, headers)?;
                    repo::messages::set_sender_verification(&tx, message_id, verification)?;
                }
                let own_header = repo::text_readings::has_own_header(&tx, message_id)?;
                repo::text_readings::note(
                    &tx,
                    message_id,
                    repo::text_readings::TextReading {
                        repairable: body.repairable,
                        repaired: false,
                        own_header,
                    },
                )?;
                if body.read_again {
                    repo::messages::read_body_again_later(&tx, message_id)?;
                }
                // The files listed with the body decide the paperclip, as
                // when the attachments are listed on their own.
                repo::messages::store_body(
                    &tx,
                    message_id,
                    body.text.as_deref(),
                    body.html.as_deref(),
                    None,
                    repo::messages::carries_files(&tx, message_id)?,
                    Some(&body.snippet),
                )?;
                if let Some(headers) = &body.headers {
                    repo::messages::fill_list_headers(
                        &tx,
                        message_id,
                        headers.list_unsubscribe.as_deref(),
                        headers.list_unsubscribe_post.as_deref(),
                        headers.list_id.as_deref(),
                        headers.list_post.as_deref(),
                    )?;
                }
                repo::search::index_message(&tx, message_id)?;
                let _ = repo::sync_failures::clear_content(&tx, message_id);
                // Rules that waited for this body go on (#238).
                if let Some(resumed) = crate::rules::resume(&tx, message_id)?
                    && resumed.announced
                {
                    fresh.push(resumed.thread_id);
                }
                if let Some(thread_id) = thread_id
                    && !thread_ids.contains(&thread_id)
                {
                    thread_ids.push(thread_id);
                }
                if !body.calendar_parts.is_empty() {
                    calendar_events.push((message_id, body.calendar_parts));
                }
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok((thread_ids, fresh, calendar_events))
        })
        .await?;
    crate::sync::ingest::store_calendar_events(
        ctx,
        account_id,
        calendar_events,
        crate::sync::ingest::Arrival::Received,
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
    Ok(())
}

/// Carries out the account's due changes and sends, as a pass does. Returns
/// whether to go on with more that are due.
#[cfg(test)]
async fn execute_actions(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<bool> {
    let ends = Instant::now() + crate::queue::MAX_SLICE_DURATION;
    let (_wake, mut send_rx) = mpsc::channel(1);
    let changes = execute_changes(ctx, config, c, ends);
    let (more, sent) = sends::beside(ctx, config, c, &mut send_rx, changes).await?;
    Ok(sent.leaves_work(ctx, config.id).await? || more)
}

/// Carries out the account's due actions but its sends (see [`sends`]) until
/// `ends`, though at least the first of them. Returns whether to go on with
/// more that are due.
async fn execute_changes(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    ends: Instant,
) -> Result<bool> {
    let account_id = config.id;
    // What the last plan had, if none of it could be claimed.
    let mut unclaimed = Vec::new();
    let more = || {
        ctx.db
            .read(move |conn| repo::actions::has_due_except_send(conn, account_id, now_ms()))
    };
    loop {
        let server = archive_by_date::Server::Jmap(c);
        archive_by_date::make_folders(ctx, config, server, ends).await?;
        let plan = ctx.db.read(move |conn| changes::plan(conn, account_id));
        let mut plan = plan.await?;
        let planned = std::mem::take(&mut plan.actions);
        if planned.is_empty() {
            // Mail can wait for a folder that the next turn makes.
            return more().await;
        }
        if planned == unclaimed {
            return Ok(false);
        }
        let mut went_on = changes::send(ctx, account_id, c, &mut plan, ends).await?;
        for action in plan.alone {
            went_on |= execute_alone(ctx, config, c, action).await?;
        }
        if Instant::now() >= ends {
            return more().await;
        }
        // Undo can have taken back all that was planned. What came after it
        // is next then.
        unclaimed = if went_on { Vec::new() } else { planned };
    }
}

/// Carries out an action by itself. Returns whether it made room for the next,
/// as one that is put off does too.
async fn execute_alone(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: repo::actions::PendingAction,
) -> Result<bool> {
    let action_id = action.id;
    let due = action.clone();
    let (put_off, claimed) = ctx
        .db
        .write(move |conn| {
            if repo::actions::wait_for_moves(conn, &due)? {
                return Ok((true, false));
            }
            Ok((false, repo::actions::try_claim(conn, action_id)?))
        })
        .await?;
    if !claimed {
        return Ok(put_off);
    }
    execute_claimed(ctx, config, c, action, false).await?;
    Ok(true)
}

/// Carries out an action that was claimed, and notes how it went. Returns an
/// error that ends the pass. One that the server has no room for `beside` the
/// account's other requests waits as it did, without a word of it.
async fn execute_claimed(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: repo::actions::PendingAction,
    beside: bool,
) -> Result<()> {
    let action_id = action.id;
    // A send can end held or cancelled, not only done.
    let outcome = if action.kind == "send" {
        let sent = super::held::send(ctx, config, c, &action).await;
        let draft_id = action.payload["draftId"].as_i64();
        if let Some(message_id) = action.message_id.or(draft_id) {
            ctx.jmap_sends.ended(message_id);
        }
        sent
    } else {
        execute_action(ctx, config, c, &action)
            .await
            .map(|()| super::held::Finish::Done)
    };
    let state = match outcome {
        Ok(super::held::Finish::Done) => "done",
        // Held by the server, or for its time here: it says so itself.
        Ok(super::held::Finish::Waiting) => return Ok(()),
        Ok(super::held::Finish::Cancelled) => "cancelled",
        Err(error @ CoreError::SendUncertain(_)) => {
            let message = error.to_string();
            let saved = message.clone();
            ctx.db
                .write(move |conn| repo::actions::fail_uncertain(conn, action_id, &saved))
                .await?;
            ctx.bus.emit(CoreEvent::ActionState {
                action_id,
                state: "uncertain".into(),
                error: Some(message),
            });
            return Ok(());
        }
        Err(
            error @ CoreError::RateLimited {
                kind: LimitKind::Connections,
                ..
            },
        ) if beside => {
            note_each(ctx, &[action_id], |conn, id| {
                repo::actions::set_state(conn, id, "pending", None)
            })
            .await?;
            return Err(error);
        }
        Err(error) => return failed(ctx, config.id, c, &[action], error).await,
    };
    ctx.db
        .write(move |conn| repo::actions::set_state(conn, action_id, state, None))
        .await?;
    ctx.bus.emit(CoreEvent::ActionState {
        action_id,
        state: state.into(),
        error: None,
    });
    Ok(())
}

/// Notes that the claimed `actions` failed together with `error`. Returns an
/// error that ends the pass, as the account waits as a whole then.
async fn failed(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    actions: &[repo::actions::PendingAction],
    error: CoreError,
) -> Result<()> {
    let ids = actions.iter().map(|action| action.id).collect::<Vec<_>>();
    match error {
        CoreError::Auth(_) | CoreError::NeedsReauth => {
            let (message, retry_at) = (error.to_string(), now_ms() + 60_000);
            note_each(ctx, &ids, move |conn, id| {
                repo::actions::bump_attempt(conn, id, retry_at, &message)
            })
            .await?;
            Err(error)
        }
        CoreError::RateLimited { .. } => {
            crate::queue::defer_limited(ctx, &ids, &error).await?;
            Err(error)
        }
        error => record_failure(ctx, account_id, c, actions, error).await,
    }
}

/// Why the server didn't change an Email.
enum Unchanged {
    /// For this one, or for the whole account.
    Itself(CoreError),
    /// For this one, or for another one of the same call. RFC 8620 (section
    /// 5.3) has a server answer for each by itself, but Stalwart makes all
    /// changes of a call or none: when another device changes one of the
    /// Emails at that moment, it answers `forbidden` for the others too.
    Unclear(CoreError),
}

impl Unchanged {
    /// Reads the `error` of an Email, the only one of its call or one of
    /// several.
    fn read(error: jmap_client::Error, alone: bool) -> Self {
        let forbidden = matches!(
            &error,
            jmap_client::Error::Set(error) if error.type_ == SetErrorType::Forbidden
        );
        let error = client::map_error(error);
        if forbidden && !alone {
            Self::Unclear(error)
        } else {
            Self::Itself(error)
        }
    }

    /// Whether the server didn't refuse the Email, but failed another way, as
    /// when it is busy.
    fn is_trouble(&self) -> bool {
        matches!(self, Self::Itself(error) if !matches!(error, CoreError::JmapRefused(_)))
    }

    /// The error of the Email, which only counts as refused when that is
    /// clear.
    fn into_error(self) -> CoreError {
        match self {
            Self::Unclear(CoreError::JmapRefused(reason)) => CoreError::Jmap(reason),
            Self::Unclear(error) | Self::Itself(error) => error,
        }
    }
}

/// Actions failed: they are tried again later, a few times when the server
/// doesn't let this account make the change and more often otherwise. Then
/// they end, and their messages show as the server has them again.
async fn record_failure(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    actions: &[repo::actions::PendingAction],
    mut error: CoreError,
) -> Result<()> {
    let refused = matches!(error, CoreError::JmapRefused(_));
    let ends = matches!(
        error,
        CoreError::ScheduledElsewhere | CoreError::NotSent(_) | CoreError::RecipientsRefused(_)
    );
    let most = |action: &repo::actions::PendingAction| match action.kind.as_str() {
        "send" if ends || !c.supports_submission => 1,
        "send" => crate::queue::MAX_ATTEMPTS,
        // Emptying a mailbox gets further with each try, though some of its
        // mail is refused.
        _ if refused && action.message_id.is_some() => MAX_REFUSALS,
        _ => crate::queue::MAX_ATTEMPTS,
    };
    let (ended, mut again) = actions
        .iter()
        .partition::<Vec<_>, _>(|action| action.attempts + 1 >= most(action));
    if !ended.is_empty() {
        // Read before the actions end, as they are tried again when the
        // server can't say.
        match on_server(ctx, c, &ended).await {
            Ok(emails) => {
                for action in ended {
                    crate::queue::fail_action(ctx, action, &error).await?;
                }
                for emails in in_parts(emails, crate::CHANGES_AT_ONCE) {
                    show_as_on_server(ctx, account_id, emails).await?;
                }
            }
            Err(unread) => {
                error = unread;
                again.extend(ended);
            }
        }
    }
    let Some(first) = again.first() else {
        return Ok(());
    };
    // At one time, to go out together again.
    let attempts = again.iter().map(|action| action.attempts + 1).max();
    let retry_at = now_ms() + crate::queue::retry_delay(attempts.unwrap_or_default(), first.id);
    let message = error.to_string();
    tracing::warn!(account_id, actions = again.len(), kind = %first.kind, error = %message, "JMAP action retry scheduled");
    let again = again.iter().map(|action| action.id).collect::<Vec<_>>();
    let unsure = crate::queue::may_have_run(&error);
    note_each(ctx, &again, move |conn, id| {
        if unsure {
            repo::actions::note_may_have_run(conn, id)?;
        }
        repo::actions::bump_attempt(conn, id, retry_at, &message)
    })
    .await
}

/// The Emails of the messages that `actions` change, as [`show_as_on_server`]
/// takes them. None for a send, whose draft stays as it is here.
async fn on_server(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    actions: &[&repo::actions::PendingAction],
) -> Result<Vec<Email>> {
    let messages = actions.iter().filter(|action| action.kind != "send");
    let messages = messages
        .filter_map(|action| action.message_id)
        .collect::<HashSet<_>>();
    let ids = ctx.db.read(move |conn| {
        let rows = messages.into_iter().map(|id| {
            let Some(row) = repo::messages::get_row(conn, id)? else {
                return Ok(None);
            };
            // Its draft stays in Drafts, though that Email left it.
            match row.jmap_id {
                Some(email) if repo::actions::is_noted_refused(conn, row.account_id, &email)? => {
                    Ok(None)
                }
                email => Ok(email),
            }
        });
        rows.filter_map(Result::transpose)
            .collect::<Result<Vec<_>>>()
    });
    fetch_filing(c, &ids.await?).await
}

/// Emails with nothing but their keywords and mailboxes.
pub(super) async fn fetch_filing(c: &ConnectedClient, ids: &[String]) -> Result<Vec<Email>> {
    let mut emails = Vec::with_capacity(ids.len());
    for ids in ids.chunks(max_objects_in_get(c)) {
        let mut request = c.request();
        request
            .get_email()
            .account_id(&c.account_id)
            .ids(ids.iter().cloned())
            .properties([
                EmailProperty::Id,
                EmailProperty::MailboxIds,
                EmailProperty::Keywords,
            ]);
        let mut found: EmailGetResponse =
            c.send_single(request).await.map_err(client::map_error)?;
        emails.extend(found.take_list());
    }
    Ok(emails)
}

/// Show messages read, starred, labeled and filed as the server has them,
/// after a change made here didn't go through. What another action still
/// changes stays.
async fn show_as_on_server(ctx: &SyncCtx, account_id: i64, emails: Vec<Email>) -> Result<()> {
    if emails.is_empty() {
        return Ok(());
    }
    let thread_ids = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut thread_ids = HashSet::new();
            for mut email in emails {
                let Some(row) = repo::messages::by_jmap_id(&tx, account_id, &email.take_id())?
                else {
                    continue;
                };
                let (marking, _) = repo::actions::jmap_reconciliation_guards(&tx, row.id)?;
                if !marking {
                    let keywords = email
                        .keywords()
                        .into_iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    let has = |keyword: &str| keywords.iter().any(|set| set == keyword);
                    repo::messages::set_flags(&tx, row.id, has("$seen"), has("$flagged"))?;
                    repo::labels::reconcile_keywords(&tx, row.id, &keywords)?;
                    crate::ignored_mail::note_keywords(&tx, row.id, &keywords, true)?;
                }
                let mailboxes = email
                    .mailbox_ids()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                file_as_on_server(&tx, account_id, &row, &mailboxes)?;
                thread_ids.extend(row.thread_id);
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok(thread_ids.into_iter().collect::<Vec<_>>())
        })
        .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}

/// File a message in the server's `mailboxes`, as far as its queued moves
/// leave that (see [`with_queued_moves`]). Returns whether it was anywhere
/// else, or None when that puts it nowhere, as none of them is listed here
/// yet.
fn file_as_on_server(
    conn: &Connection,
    account_id: i64,
    row: &repo::messages::MessageRow,
    mailboxes: &[String],
) -> Result<Option<bool>> {
    let mut folders = Vec::new();
    for mailbox in mailboxes {
        folders.extend(repo::folders::by_jmap_id(conn, account_id, mailbox)?);
    }
    let filed = with_queued_moves(conn, row.id, &folders)?;
    let Some(&home) = filed.first() else {
        return Ok(None);
    };
    let here = repo::messages::filed_in(conn, row.id)?;
    let here: HashSet<_> = here.into_iter().map(|(id, _)| id).collect();
    let there: HashSet<_> = filed.iter().copied().collect();
    if row.folder_id == Some(home) && here == there {
        return Ok(Some(false));
    }
    repo::messages::set_uid_and_folder(conn, row.id, home, None)?;
    repo::gmail::set_message_folders(conn, row.id, &filed)?;
    Ok(Some(true))
}

enum RemoteMessage {
    Gone,
    Unlinked,
    Linked(String),
}

async fn remote_message(ctx: &SyncCtx, message_id: Option<i64>) -> Result<RemoteMessage> {
    let Some(message_id) = message_id else {
        return Ok(RemoteMessage::Gone);
    };
    ctx.db
        .read(move |conn| {
            Ok(match repo::messages::get_row(conn, message_id)? {
                None => RemoteMessage::Gone,
                Some(row) => match row.jmap_id {
                    Some(id) => RemoteMessage::Linked(id),
                    None => RemoteMessage::Unlinked,
                },
            })
        })
        .await
}

fn linked_or_retry(remote: &RemoteMessage) -> Result<Option<&str>> {
    match remote {
        RemoteMessage::Gone => Ok(None),
        RemoteMessage::Unlinked => Err(CoreError::Jmap(
            "message is waiting for its JMAP remote id".into(),
        )),
        RemoteMessage::Linked(id) => Ok(Some(id)),
    }
}

/// An error for a change that goes out once its message is on the server, but
/// not for a message that isn't here any more.
fn gone_or_retry(remote: &RemoteMessage) -> Result<()> {
    match linked_or_retry(remote)? {
        None => Ok(()),
        Some(_) => Err(CoreError::Jmap("label action has no JMAP keyword".into())),
    }
}

async fn execute_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let remote_id = remote_message(ctx, action.message_id).await?;
    match action.kind.as_str() {
        "empty_trash" => {
            let folder_id = action.payload["folderId"]
                .as_i64()
                .ok_or_else(|| CoreError::Jmap("Trash purge has no mailbox".into()))?;
            let folder = ctx
                .db
                .read(move |conn| repo::folders::get(conn, folder_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("Trash mailbox".into()))?;
            if folder.account_id != config.id || folder.role.as_deref() != Some(roles::TRASH) {
                return Err(CoreError::Jmap(
                    "Trash purge mailbox belongs to another account".into(),
                ));
            }
            let mailbox_id = folder
                .jmap_id
                .ok_or_else(|| CoreError::Jmap("Trash mailbox has no remote id".into()))?;
            let mut snapshot_ids = crate::sync::snapshot_trash_ids(ctx, config.id).await?;
            let ids = query_mailbox_ids(c, &mailbox_id).await?;
            let deletion = std::slice::from_ref(action);
            let (kept, refused) = purge_emails(ctx, c, deletion, &ids, &[mailbox_id]).await?;
            let kept = refile(ctx, config.id, kept).await?;
            if let Some(unchanged) = refused.into_values().next() {
                return Err(unchanged.into_error());
            }
            let filed = filed_since(ctx, deletion).await?;
            snapshot_ids.retain(|id| !kept.contains(id) && !filed.contains_key(id));
            crate::sync::finish_empty_trash(ctx, config.id, snapshot_ids).await
        }
        // The original of a message moved to another account goes once
        // the copy is in place, as RFC 8620 (5.4) moves between accounts.
        "remove_transferred" => {
            if let Some(remote_id) = linked_or_retry(&remote_id)? {
                destroy_email_if_present(c, remote_id).await?;
            }
            crate::sync::finish_permanent_delete(ctx, action.message_id).await
        }
        "mark_folder_read" => {
            let Some(folder_id) = action.payload["folderId"].as_i64() else {
                return Ok(());
            };
            let before = action.payload["before"]
                .as_i64()
                .unwrap_or_else(crate::models::now_ms);
            let folder = ctx
                .db
                .read(move |conn| repo::folders::get(conn, folder_id))
                .await?;
            // The mailbox went away since: nothing of it is left to mark.
            let Some((mailbox_id, role)) = folder
                .filter(|folder| folder.account_id == config.id)
                .and_then(|folder| Some((folder.jmap_id?, folder.role)))
            else {
                return Ok(());
            };
            // Sent doesn't show those of its messages that were thrown away.
            let hidden = if role.as_deref() == Some(roles::SENT) {
                thrown_away_mailboxes(ctx, config.id).await?
            } else {
                Vec::new()
            };
            let refused = mark_mailbox_read(c, &mailbox_id, &hidden, before).await?;
            if !refused.is_empty() && action.attempts + 1 < MAX_REFUSALS {
                return Err(CoreError::JmapRefused(
                    "some of the mailbox's messages can't be marked read".into(),
                ));
            }
            show_as_on_server(ctx, config.id, fetch_filing(c, &refused).await?).await
        }
        // RFC 9007 spells it in lowercase; a receipt goes after the mark,
        // as RFC 3503 asks of IMAP.
        "read_receipt" => {
            if let Some(remote_id) = linked_or_retry(&remote_id)? {
                apply_message_mutation(
                    ctx,
                    action.message_id,
                    c.email_set_keyword(remote_id, MDN_SENT, true).await,
                )
                .await?;
            }
            send_read_receipt(ctx, config, c, action).await
        }
        // What changes mail on the server goes out with others (see
        // `changes`). This is about mail that isn't there, or not yet.
        "delete_permanently" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            if !crate::sync::is_local_only_draft(ctx, message_id).await? {
                gone_or_retry(&remote_id)?;
            }
            let deletion = std::slice::from_ref(action);
            if filed_since(ctx, deletion).await?.contains_key(&message_id) {
                return Ok(());
            }
            crate::sync::finish_permanent_delete(ctx, Some(message_id)).await
        }
        kind if repo::actions::files_mail(kind) || repo::actions::marks_mail(kind) => {
            // The server has no copy of the draft: the local move is all.
            if repo::actions::files_mail(kind)
                && let Some(message_id) = action.message_id
                && crate::sync::is_local_only_draft(ctx, message_id).await?
            {
                return Ok(());
            }
            gone_or_retry(&remote_id)
        }
        "save_draft" => save_draft_action(ctx, config, c, action).await,
        "delete_draft" => drafts::delete(ctx, config, c, action).await,
        "snooze" | "unsnooze" | "show_in" => Ok(()),
        other => Err(CoreError::Jmap(format!(
            "unsupported queued JMAP action: {other}"
        ))),
    }
}

/// Mark a mailbox's unread messages that arrived before `before` (in
/// milliseconds) seen (#234), but for those also in one of `hidden`. JMAP has
/// no call for a whole mailbox, so each round asks for as many unread ones as
/// one Email/set takes and marks them, until none are left. Returns those the
/// server doesn't let this account mark, as when one is in another mailbox too
/// that doesn't allow it.
async fn mark_mailbox_read(
    c: &ConnectedClient,
    mailbox_id: &str,
    hidden: &[String],
    before: i64,
) -> Result<Vec<String>> {
    use jmap_client::core::query::Filter;
    use jmap_client::email::query::Filter as Email;

    let batch = c
        .client
        .session()
        .core_capabilities()
        .map_or(1, |caps| caps.max_objects_in_set().clamp(1, 500));
    let mut previous = Vec::new();
    let mut refused = Vec::new();
    loop {
        let mut conditions: Vec<Filter<Email>> = vec![
            Email::in_mailbox(mailbox_id).into(),
            Email::not_keyword("$seen").into(),
            Email::before(before / 1000).into(),
        ];
        if !hidden.is_empty() {
            conditions.push(Filter::not(hidden.iter().map(Email::in_mailbox)));
        }
        let mut request = c.request();
        // The refused ones stay unread, ahead of what is left, newest first.
        request
            .query_email()
            .account_id(&c.account_id)
            .sort([jmap_client::email::query::Comparator::received_at().descending()])
            .position(i32::try_from(refused.len()).unwrap_or(i32::MAX))
            .limit(batch)
            .filter(Filter::and(conditions));
        let response: QueryResponse = c.send_single(request).await.map_err(client::map_error)?;
        let ids = response.ids().to_vec();
        if ids.is_empty() {
            return Ok(refused);
        }
        // A server that answers with what it was just asked to mark isn't
        // marking: stop rather than ask forever.
        if ids == previous {
            return Err(CoreError::Jmap(
                "the server still lists the messages it was asked to mark read".into(),
            ));
        }
        let mut request = c.request();
        {
            let set = request.set_email().account_id(&c.account_id);
            for id in &ids {
                set.update(id).keyword("$seen", true);
            }
        }
        match c.send_single::<EmailSetResponse>(request).await {
            Ok(mut response) => {
                for id in &ids {
                    match response.updated(id) {
                        Ok(_) => {}
                        Err(jmap_client::Error::Set(error))
                            if error.type_ == SetErrorType::NotFound => {}
                        Err(error) if client::is_refusal(&error) => refused.push(id.clone()),
                        Err(error) => return Err(client::map_error(error)),
                    }
                }
            }
            Err(error) if client::is_refusal(&error) => refused.extend_from_slice(&ids),
            Err(error) => return Err(client::map_error(error)),
        }
        previous = ids;
    }
}

async fn query_mailbox_ids(c: &ConnectedClient, mailbox_id: &str) -> Result<Vec<String>> {
    query_all("Trash query", |position| async move {
        let mut request = c.request();
        request
            .query_email()
            .account_id(&c.account_id)
            .position(position)
            .limit(PAGE)
            .calculate_total(true)
            .sort([jmap_client::email::query::Comparator::received_at().descending()])
            .filter(jmap_client::email::query::Filter::in_mailbox(mailbox_id));
        c.send_single::<QueryResponse>(request).await
    })
    .await
}

/// An Email's id, and the mailboxes it is in.
type Filed = (String, Vec<String>);

/// Where the server has these Emails, and the state of its mail then.
async fn read_filed(
    c: &ConnectedClient,
    ids: &[String],
) -> jmap_client::Result<(String, Vec<Filed>)> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids(ids.iter().cloned())
        .properties([EmailProperty::Id, EmailProperty::MailboxIds]);
    let mut found: EmailGetResponse = c.send_single(request).await?;
    let state = found.take_state();
    let mail = found.take_list().into_iter().map(|mut email| {
        let mailboxes = email.mailbox_ids().into_iter().map(str::to_owned);
        let mailboxes: Vec<_> = mailboxes.collect();
        (email.take_id(), mailboxes)
    });
    Ok((state, mail.collect()))
}

/// The account's Trash and Spam, by JMAP id.
async fn thrown_away_mailboxes(ctx: &SyncCtx, account_id: i64) -> Result<Vec<String>> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .prepare(
                    "SELECT jmap_id FROM folders
                     WHERE account_id = ?1 AND role IN ('trash', 'spam') AND jmap_id IS NOT NULL",
                )?
                .query_map(params![account_id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
}

/// See [`repo::actions::filed_since`].
async fn filed_since(
    ctx: &SyncCtx,
    deletions: &[repo::actions::PendingAction],
) -> Result<HashMap<i64, Option<String>>> {
    let deletions = deletions.to_vec();
    ctx.db
        .read(move |conn| repo::actions::filed_since(conn, &deletions))
        .await
}

/// The Emails that a deletion left in other mailboxes, and those that the
/// server didn't change, each with its reason.
type Purged = (Vec<Filed>, HashMap<String, Unchanged>);

/// Delete Emails for good from the mailboxes `emptied`, but for those filed
/// elsewhere since the `deletions` were queued. Destroying one takes it out of
/// every mailbox, so one that is also in another only leaves these (RFC 8621
/// sections 2 and 4.6). Returns those, with where they still are.
async fn purge_emails(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    deletions: &[repo::actions::PendingAction],
    ids: &[String],
    emptied: &[String],
) -> Result<Purged> {
    let mut all = Purged::default();
    for batch in ids.chunks(changes::most_at_once(c)) {
        let mut tries = 1;
        let (kept, refused) = loop {
            let (state, mut mail) = read_filed(c, batch).await.map_err(client::map_error)?;
            // Looked up last, so that mail just taken out of there stays.
            let filed = filed_since(ctx, deletions).await?;
            let filed: HashSet<_> = filed.into_values().flatten().collect();
            mail.retain(|(id, _)| !filed.contains(id));
            match purge_batch(c, state, mail, emptied).await {
                // Mail changed since the batch was read, so one of these may
                // be in another mailbox by now.
                Err(jmap_client::Error::Method(error))
                    if error.p_type == MethodErrorType::StateMismatch
                        && tries < MAX_PURGE_TRIES =>
                {
                    tries += 1;
                }
                purged => break purged.map_err(client::map_error)?,
            }
        };
        all.0.extend(kept);
        all.1.extend(refused);
    }
    Ok(all)
}

/// [`purge_emails`] for the Emails `ids` that the server refused together, each
/// in a call of its own, all in one request. Once the server takes one of them
/// after all, its mail is in another state than the calls after it ask for. So
/// these change nothing, and go again later.
async fn purge_one_by_one(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    deletions: &[repo::actions::PendingAction],
    ids: &[String],
    emptied: &[String],
) -> Result<Purged> {
    let (state, mut mail) = read_filed(c, ids).await.map_err(client::map_error)?;
    let filed = filed_since(ctx, deletions).await?;
    let filed: HashSet<_> = filed.into_values().flatten().collect();
    mail.retain(|(id, _)| !filed.contains(id));
    for (_, mailboxes) in &mut mail {
        mailboxes.retain(|mailbox| !emptied.contains(mailbox));
    }
    if mail.is_empty() {
        return Ok(Purged::default());
    }
    let calls = mail.iter().map(|(id, elsewhere)| {
        let mut set = json!({"accountId": c.account_id, "ifInState": state});
        if elsewhere.is_empty() {
            set["destroy"] = json!([id]);
        } else {
            // Null takes it out of one (RFC 8620 section 5.3).
            let out = emptied
                .iter()
                .map(|mailbox| (format!("mailboxIds/{mailbox}"), Value::Null));
            set["update"] = json!({ id: out.collect::<serde_json::Map<_, _>>() });
        }
        ("Email/set", set)
    });
    let using = [client::CORE_CAPABILITY, client::MAIL_CAPABILITY];
    let answers = c.calls(&using, calls.collect()).await;
    let answers = answers.map_err(client::map_error)?;
    let (mut kept, mut refused) = Purged::default();
    for ((id, elsewhere), answer) in mail.into_iter().zip(answers) {
        let set = methods::done(answer, "Email/set");
        let set = set.and_then(|set| Ok(serde_json::from_value::<EmailSetResponse>(set)?));
        let mut set = match set {
            Ok(set) => set,
            Err(error) => {
                refused.insert(id, Unchanged::Itself(error));
                continue;
            }
        };
        let destroys = elsewhere.is_empty();
        let went = still_there(if destroys {
            set.destroyed(&id)
        } else {
            set.updated(&id).map(|_| ())
        });
        match went {
            Ok(true) if !destroys => kept.push((id, elsewhere)),
            Ok(_) => {}
            Err(error) => {
                refused.insert(id, Unchanged::read(error, true));
            }
        }
    }
    Ok((kept, refused))
}

/// One batch of [`purge_emails`]. The server refuses it, as a
/// `stateMismatch`, when any mail changed after this read where it is.
async fn purge_batch(
    c: &ConnectedClient,
    state: String,
    mut mail: Vec<Filed>,
    emptied: &[String],
) -> jmap_client::Result<Purged> {
    for (_, mailboxes) in &mut mail {
        mailboxes.retain(|mailbox| !emptied.contains(mailbox));
    }
    let (mut kept, destroyed): (Vec<_>, Vec<_>) = mail
        .into_iter()
        .partition(|(_, elsewhere)| !elsewhere.is_empty());
    let mut refused = HashMap::new();
    if kept.is_empty() && destroyed.is_empty() {
        return Ok((kept, refused));
    }
    let mut request = c.request();
    let set = request
        .set_email()
        .account_id(&c.account_id)
        .if_in_state(state)
        .destroy(destroyed.iter().map(|(id, _)| id));
    for (id, _) in &kept {
        let email = set.update(id);
        for mailbox in emptied {
            email.mailbox_id(mailbox, false);
        }
    }
    let mut response: EmailSetResponse = c.send_single(request).await?;
    let alone = kept.len() + destroyed.len() == 1;
    let mut went_through = |id: &String, outcome: jmap_client::Result<bool>| match outcome {
        Ok(was_there) => was_there,
        Err(error) => {
            refused.insert(id.clone(), Unchanged::read(error, alone));
            false
        }
    };
    for (id, _) in &destroyed {
        went_through(id, still_there(response.destroyed(id)));
    }
    kept.retain(|(id, _)| went_through(id, still_there(response.updated(id).map(|_| ()))));
    Ok((kept, refused))
}

/// File mail as the server has it, but for its queued moves and copies, and
/// return those messages. One only in mailboxes not listed here yet isn't
/// among them: the next sync brings it back with its mailbox.
async fn refile(ctx: &SyncCtx, account_id: i64, mail: Vec<Filed>) -> Result<HashSet<i64>> {
    let mut filed = HashSet::new();
    for mail in in_parts(mail, crate::CHANGES_AT_ONCE) {
        let (messages, thread_ids) = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let (mut messages, mut thread_ids) = (HashSet::new(), HashSet::new());
                for (remote_id, mailboxes) in mail {
                    let Some(row) = repo::messages::by_jmap_id(&tx, account_id, &remote_id)? else {
                        continue;
                    };
                    let Some(elsewhere) = file_as_on_server(&tx, account_id, &row, &mailboxes)?
                    else {
                        continue;
                    };
                    messages.insert(row.id);
                    if elsewhere {
                        thread_ids.extend(row.thread_id);
                    }
                }
                for &thread_id in &thread_ids {
                    repo::threads::recompute(&tx, thread_id)?;
                }
                tx.commit()?;
                Ok((messages, thread_ids.into_iter().collect::<Vec<_>>()))
            })
            .await?;
        if !thread_ids.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        filed.extend(messages);
    }
    Ok(filed)
}

async fn apply_message_mutation<T>(
    ctx: &SyncCtx,
    message_id: Option<i64>,
    outcome: std::result::Result<T, jmap_client::Error>,
) -> Result<()> {
    match outcome {
        Ok(_) => Ok(()),
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => {
            let Some(message_id) = message_id else {
                return Ok(());
            };
            let (thread_id, raw_path) = ctx
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let row = repo::messages::get_row(&tx, message_id)?;
                    let thread_id = row.as_ref().and_then(|row| row.thread_id);
                    let raw_path = row.and_then(|row| row.raw_path);
                    repo::messages::delete(&tx, message_id)?;
                    if let Some(thread_id) = thread_id {
                        repo::threads::recompute(&tx, thread_id)?;
                    }
                    tx.commit()?;
                    Ok((thread_id, raw_path))
                })
                .await?;
            if let Some(path) = raw_path {
                let _ = tokio::fs::remove_file(path).await;
            }
            if let Some(thread_id) = thread_id {
                ctx.bus.emit(CoreEvent::MailUpdated {
                    thread_ids: vec![thread_id],
                });
            }
            Ok(())
        }
        Err(error) => Err(client::map_error(error)),
    }
}

async fn destroy_email_if_present(c: &ConnectedClient, remote_id: &str) -> Result<()> {
    destroy_email(c, remote_id).await.map(|_| ())
}

/// Destroy Email `remote_id`, and say whether it was still there.
async fn destroy_email(c: &ConnectedClient, remote_id: &str) -> Result<bool> {
    still_there(c.email_destroy(remote_id).await).map_err(client::map_error)
}

/// Whether an Email the server was asked to change was still there.
fn still_there(changed: jmap_client::Result<()>) -> jmap_client::Result<bool> {
    match changed {
        Ok(()) => Ok(true),
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Destroy Email `remote_id`, which waits in Scheduled with no submission
/// to send it, and say whether it was still there. Cyrus lets only a
/// submission take mail out of Scheduled, and refuses: the message stays on
/// the server, out of the way of the draft's new Email.
async fn destroy_in_scheduled(c: &ConnectedClient, remote_id: &str) -> Result<bool> {
    match c.email_destroy(remote_id).await {
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::Forbidden => {
            tracing::info!(%error, "the JMAP server keeps a message in Scheduled");
            Ok(true)
        }
        Ok(()) => Ok(true),
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => Ok(false),
        Err(error) => Err(client::map_error(error)),
    }
}

/// The Email of draft `draft_id` while the draft is an agent's.
async fn agent_upload(ctx: &SyncCtx, draft_id: i64) -> Result<Option<String>> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT m.jmap_id
                     FROM agent_drafts d JOIN messages m ON m.id = d.draft_id
                     WHERE d.draft_id = ?1 AND m.jmap_id IS NOT NULL",
                    params![draft_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
}

/// Whether Email `email_id` is in Drafts, `drafts`, still. Another app that
/// changes a draft writes a new Email, and one that sends it files it.
async fn in_drafts(c: &ConnectedClient, email_id: &str, drafts: &str) -> Result<bool> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids([email_id])
        .properties([jmap_client::email::Property::MailboxIds]);
    let mut response = c
        .send_single::<jmap_client::core::response::EmailGetResponse>(request)
        .await
        .map_err(client::map_error)?;
    Ok(response
        .take_list()
        .first()
        .is_some_and(|email| email.mailbox_ids().contains(&drafts)))
}

/// Link the draft to its Email `remote`. With `removes_before` the one it was
/// linked to is no longer needed: its removal is queued, and it is returned
/// with the action that does that. So is the Email of each of the `copies`,
/// the same draft once more, which go from this device in the same step.
async fn persist_remote_draft(
    ctx: &SyncCtx,
    draft_id: i64,
    remote: NewVersion,
    removes_before: bool,
    copies: Vec<repo::draft_versions::Copy>,
) -> Result<Vec<drafts::Replaced>> {
    let NewVersion {
        id,
        blob,
        thread,
        made_from,
    } = remote;
    let open_drafts = ctx.open_drafts.clone();
    let (thread_ids, before, gone) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let account_id = tx.query_row(
                "SELECT account_id FROM messages WHERE id=?1",
                params![draft_id],
                |row| row.get::<_, i64>(0),
            )?;
            let draft_folder_id = repo::folders::by_jmap_role(&tx, account_id, roles::DRAFTS)?
                .map(|folder| folder.id)
                .ok_or_else(|| {
                    CoreError::Jmap("local Drafts mailbox projection is missing".into())
                })?;
            let mut before = Vec::new();
            let mut gone = Vec::new();
            for copy in copies {
                if open_drafts.is_open(copy.id) {
                    continue;
                }
                let Some(removed) = repo::draft_versions::remove_copy(&tx, draft_id, &copy)? else {
                    continue;
                };
                gone.push(removed);
                if let Some(email) = copy.email {
                    let removal =
                        repo::draft_versions::remove(&tx, account_id, None, Some(&email), None)?;
                    before.push(drafts::Replaced {
                        email,
                        removal,
                        copy: true,
                    });
                }
            }
            let linked =
                repo::draft_versions::link(&tx, draft_id, &id, blob.as_deref(), removes_before)?;
            if let Some(date) = made_from {
                repo::draft_versions::forget_import(&tx, draft_id)?;
                // As after a sync, the draft is only changed since then if its
                // date is another (see `kept_as_draft`).
                tx.execute(
                    "UPDATE messages SET internal_date=?2 WHERE id=?1",
                    params![draft_id, date],
                )?;
            }
            before.extend(linked.map(|(email, removal)| drafts::Replaced {
                email,
                removal,
                copy: false,
            }));
            // A move that waits takes the Email out of Drafts next.
            let (_, moving) = repo::actions::jmap_reconciliation_guards(&tx, draft_id)?;
            if !moving {
                tx.execute(
                    "UPDATE messages SET folder_id=?2 WHERE id=?1 AND is_draft=1",
                    params![draft_id, draft_folder_id],
                )?;
                repo::gmail::set_message_folders(&tx, draft_id, &[draft_folder_id])?;
            }
            let mut thread_ids =
                Vec::from_iter(repo::messages::get_row(&tx, draft_id)?.and_then(|r| r.thread_id));
            // The draft joins the conversation the server put it in, as in a
            // sync, when that is here already.
            if let Some(thread) = thread {
                match repo::threads::by_jmap_id(&tx, account_id, &thread)? {
                    Some(joined) if !thread_ids.contains(&joined) => {
                        tx.execute(
                            "UPDATE messages SET thread_id=?2 WHERE id=?1",
                            params![draft_id, joined],
                        )?;
                        thread_ids.push(joined);
                    }
                    Some(_) => {}
                    None => {
                        tx.execute(
                            "UPDATE threads SET jmap_id=?2 WHERE jmap_id IS NULL
                               AND id=(SELECT thread_id FROM messages WHERE id=?1)",
                            params![draft_id, thread],
                        )?;
                    }
                }
            }
            for thread_id in &thread_ids {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            thread_ids.extend(gone.iter().filter_map(|copy| copy.thread));
            tx.commit()?;
            Ok((thread_ids, before, gone))
        })
        .await?;
    let mut originals = Vec::new();
    for copy in gone {
        for path in copy.staged {
            crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
        }
        originals.extend(copy.original);
    }
    publish_changes(ctx, thread_ids, originals).await;
    Ok(before)
}

async fn build_draft_message(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
) -> Result<(String, Vec<u8>)> {
    let (detail, reply_to, bcc, references, in_reply_to, stored_message_id, attachments) = ctx
        .db
        .read(move |conn| {
            let detail = repo::messages::detail(conn, draft_id)?;
            let reply_to =
                repo::sender_identities::get_verified(conn, detail.account_id, &detail.from.email)?
                    .and_then(|identity| identity.reply_to());
            let (bcc_json, stored_message_id): (String, Option<String>) = conn.query_row(
                "SELECT bcc_json,message_id FROM messages WHERE id=?1 AND is_draft=1",
                params![draft_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let (references, in_reply_to) = repo::messages::draft_reply_headers(conn, draft_id)?;
            let mut stmt = conn.prepare(
                "SELECT file_path,filename,mime_type FROM draft_attachments WHERE draft_id=?1",
            )?;
            let attachments = stmt
                .query_map(params![draft_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let bcc = serde_json::from_str::<Vec<Address>>(&bcc_json)?;
            Ok((
                detail,
                reply_to,
                bcc,
                references,
                in_reply_to,
                stored_message_id,
                attachments,
            ))
        })
        .await?;

    let server_max_upload = c
        .client
        .session()
        .core_capabilities()
        .map(|capabilities| capabilities.max_size_upload())
        .unwrap_or(MAX_JMAP_MESSAGE_BYTES);
    let max_upload = server_max_upload.min(MAX_JMAP_MESSAGE_BYTES);
    if max_upload == 0 {
        return Err(CoreError::Jmap(
            "server does not permit JMAP message uploads".into(),
        ));
    }
    let mut estimated_size = detail
        .text_body
        .as_ref()
        .map_or(0_u64, |body| body.len() as u64)
        .saturating_add(
            detail
                .html_body
                .as_ref()
                .map_or(0_u64, |body| body.len() as u64),
        )
        .saturating_add(64 * 1024);
    let staging_root = tokio::fs::canonicalize(ctx.paths.draft_attachments_dir())
        .await
        .ok();
    let mut outgoing_attachments = Vec::new();
    for (path, filename, mime_type) in attachments {
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .map_err(|error| CoreError::Other(format!("attachment {filename}: {error}")))?;
        if !staging_root
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root))
        {
            return Err(CoreError::Other(format!(
                "attachment {filename}: refusing file outside the staging area"
            )));
        }
        let attachment_size = tokio::fs::metadata(&canonical).await?.len();
        estimated_size = estimated_size
            .saturating_add((attachment_size.saturating_add(2) / 3).saturating_mul(4))
            .saturating_add(2048);
        if estimated_size > max_upload as u64 {
            return Err(CoreError::Jmap(format!(
                "message exceeds the server or local upload limit of {} MiB",
                max_upload.div_ceil(1024 * 1024)
            )));
        }
        outgoing_attachments.push(crate::mime::OutgoingAttachment {
            mime_type: mime_type.unwrap_or_else(|| crate::queue::mime_guess_from_name(&filename)),
            filename,
            bytes: crate::file_io::read(
                canonical,
                usize::try_from(attachment_size).unwrap_or(MAX_JMAP_MESSAGE_BYTES),
                "draft attachment",
            )
            .await?,
        });
    }
    let domain = detail
        .from
        .email
        .rsplit_once('@')
        .map(|(_, value)| value)
        .unwrap_or("localhost");
    let (receipt_to, importance) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::messages::receipt_to(conn, draft_id)?,
                repo::messages::importance(conn, draft_id)?,
            ))
        })
        .await?;
    let outgoing = crate::mime::OutgoingMessage {
        from: detail.from.clone(),
        reply_to,
        to: &detail.to,
        cc: &detail.cc,
        bcc: &bcc,
        subject: &detail.subject,
        body_text: detail.text_body.as_deref().unwrap_or_default(),
        body_html: detail.html_body.as_deref(),
        in_reply_to: in_reply_to.as_deref(),
        references: &references,
        message_id: stored_message_id.as_deref(),
        message_id_domain: domain,
        attachments: outgoing_attachments,
        receipt_to: &receipt_to,
        importance,
    };
    let security_recipients = outgoing
        .to
        .iter()
        .chain(outgoing.cc)
        .chain(outgoing.bcc)
        .cloned()
        .collect();
    let (message_id, raw) = crate::mime::build_message_owned(outgoing)?;
    let raw =
        crate::mail_security::protect_draft(&ctx.db, config.id, draft_id, raw, security_recipients)
            .await?;
    if raw.len() > max_upload {
        return Err(CoreError::Jmap(format!(
            "message exceeds the server or local upload limit of {} MiB",
            max_upload.div_ceil(1024 * 1024)
        )));
    }
    let message_id = message_id.trim_matches(['<', '>']).to_owned();
    let stable_id = message_id.clone();
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET message_id=?2 WHERE id=?1 AND is_draft=1",
                params![draft_id, stable_id],
            )?;
            Ok(())
        })
        .await?;
    Ok((message_id, raw))
}

async fn save_draft_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    if !action_is_inflight(ctx, action.id).await? {
        return Ok(());
    }
    let draft_id = action.payload["draftId"]
        .as_i64()
        .or(action.message_id)
        .ok_or_else(|| CoreError::Jmap("draft save has no draftId".into()))?;
    // Read before the message is made, so that a change after it counts as one.
    // `changed` is whether the server lacks the text as it is by now.
    let (made_from, changed): (i64, bool) = ctx
        .db
        .read(move |conn| {
            let sql = "SELECT date FROM messages WHERE id=?1";
            let date = conn.query_row(sql, params![draft_id], |row| row.get(0))?;
            Ok((date, changed_here(conn, draft_id)?))
        })
        .await?;
    let saving = action.kind == "save_draft";
    if saving && changed {
        // A sync may have read already that it went out from elsewhere.
        let ended = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let ended = repo::sent_drafts::end_if_sent(&tx, draft_id)?;
            tx.commit()?;
            Ok(ended)
        });
        if let Some(send) = ended.await? {
            crate::queue::tell_uncertain(ctx, send);
        }
    }
    let (message_id, raw) = build_draft_message(ctx, config, c, draft_id).await?;
    let asks_receipt = !ctx
        .db
        .read(move |conn| repo::messages::receipt_to(conn, draft_id))
        .await?
        .is_empty();
    let draft_mailbox =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    if !action_is_inflight(ctx, action.id).await? {
        return Ok(());
    }
    let (mut existing_remote, noted) = ctx
        .db
        .read(move |conn| {
            let existing = repo::messages::get_row(conn, draft_id)?.and_then(|row| row.jmap_id);
            Ok((
                existing,
                repo::draft_versions::noted_imports(conn, draft_id)?,
            ))
        })
        .await?;
    // Read before the look at Drafts below, so that what an interrupted
    // import still adds after it makes the server refuse this one.
    let if_in_state = match noted.is_empty() {
        false => current_email_state(c).await.ok(),
        true => None,
    };
    // What no note of ours tells of is another app's or device's, whose text
    // nobody here has seen. It stays, and a sync brings it as a draft of its
    // own, while this one goes up beside it. An agent's draft gives way.
    let agents = saving && agent_upload(ctx, draft_id).await?.is_some();
    let found = if agents || !noted.is_empty() {
        drafts::unknown_versions(
            ctx,
            (config.id, draft_id),
            c,
            &draft_mailbox,
            &message_id,
            existing_remote.as_deref(),
            (&noted, agents),
        )
        .await?
    } else {
        drafts::Found::default()
    };
    // A version that an interrupted save made isn't in Drafts. Mostly it never
    // got there, but another app may have sent it, which the server shows if it
    // can search for it, or replaced it with one that can still go out.
    let mut left_drafts = false;
    if saving && !agents && found.missing {
        let sent = match sent_with(c, &draft_mailbox, &message_id).await {
            Err(jmap_client::Error::Method(error)) if cannot_search(&error) => Vec::new(),
            sent => sent.map_err(client::map_error)?,
        };
        let sent = first_that_went_out(ctx, config.id, c, sent).await?;
        left_drafts = sent.is_some();
        if let Some(sent) = sent {
            // Once the save is done, only the sent message here tells a send
            // that is queued later.
            drafts::store_sent(ctx, config, drafts::read_sent(c, &sent).await?).await?;
        } else if found.anothers {
            note_made_anew(ctx, draft_id).await?;
        }
    }
    let mut unknown = found.unknown;
    if agents && unknown.len() > 1 {
        return Err(CoreError::Jmap(
            "multiple remote drafts share this Message-ID; refusing to create another copy".into(),
        ));
    }
    if !unknown.is_empty() {
        // What cancelled this looks after what earlier saves left.
        if !action_is_inflight(ctx, action.id).await? {
            return Ok(());
        }
        // The versions this send left when it stopped aren't needed if another
        // of the user's devices sent the one before them.
        let sent = match &existing_remote {
            Some(existing) if !saving => {
                super::held::standing(ctx, config.id, c, existing, &draft_mailbox).await?
                    == Standing::Sent
            }
            _ => false,
        };
        if sent {
            for left in &unknown {
                destroy_email_if_present(c, left).await?;
            }
            if let Some(existing) = existing_remote.as_deref().filter(|_| changed) {
                return Err(changed_since_sent(ctx, config, c, draft_id, existing).await?);
            }
            ctx.db
                .write(move |conn| repo::draft_versions::forget_import(conn, draft_id))
                .await?;
            return Ok(());
        }
    }
    if agents && let Some(theirs) = unknown.pop() {
        // Another app saved the draft, or an earlier upload's answer was
        // lost. Either way, the server's version stays, not an agent's. A
        // save of the user here since goes up beside it.
        let found = Some((theirs, !noted.is_empty()));
        drafts::take_users(ctx, config, c, draft_id, found).await?;
        return Ok(());
    }
    // The version from before them may have gone out, or been replaced by one
    // that did. Nobody asks for it below, once theirs take its place.
    if saving
        && !unknown.is_empty()
        && let Some(known) = &existing_remote
        && matches!(
            super::held::standing(ctx, config.id, c, known, &draft_mailbox).await?,
            Standing::Gone | Standing::Sent
        )
    {
        note_made_anew(ctx, draft_id).await?;
    }
    // What earlier saves left there may be older than the draft is here. Each
    // takes the place of the one before, and the new version that of the last.
    for left in unknown {
        let found = NewVersion::found(left.clone());
        persist_remote_draft(ctx, draft_id, found, true, Vec::new()).await?;
        existing_remote = Some(left);
    }
    // An agent changes only its own draft. Another app that changed it wrote
    // a new Email, and one that sent, discarded or moved it took it out of
    // Drafts: the user's version stays.
    let agents = if saving {
        agent_upload(ctx, draft_id).await?
    } else {
        None
    };
    if let Some(known) = &agents
        && !in_drafts(c, known, &draft_mailbox).await?
        && !refused::never_went_out(ctx, config.id, c, known).await?
    {
        drafts::take_users(ctx, config, c, draft_id, None).await?;
        return Ok(());
    }

    let place = (draft_mailbox.as_str(), saving);
    let copies = drafts::same_drafts(ctx, config, c, draft_id, &raw, place).await?;
    let mut uploaded = c
        .upload(raw, "message/rfc822")
        .await
        .map_err(client::map_error)?;
    let blob_id = uploaded.take_blob_id();
    if !action_is_inflight(ctx, action.id).await? {
        return Ok(());
    }
    let standing = match &existing_remote {
        Some(existing) => {
            super::held::standing(ctx, config.id, c, existing, &draft_mailbox).await?
        }
        None => Standing::Gone,
    };
    let waits = match &existing_remote {
        Some(existing) if !saving && standing == Standing::Scheduled => {
            super::held::live_submission(c, existing).await?.is_some()
        }
        _ => false,
    };
    match standing {
        // An Email that left Drafts went out, from another of the user's
        // devices: it stays as the message that was sent, never replaced. A
        // send of this draft then finds it sent, but asks about a text that
        // changed here since, and a save keeps the draft as a new Email.
        Standing::Sent if !saving => {
            return match existing_remote.filter(|_| changed) {
                Some(sent) => Err(changed_since_sent(ctx, config, c, draft_id, &sent).await?),
                None => Ok(()),
            };
        }
        // Nor may a send that waits here take that one for the text here.
        Standing::Sent if changed && end_waiting_send(ctx, draft_id).await? => {
            return Box::pin(save_draft_action(ctx, config, c, action)).await;
        }
        // Nor one that an interrupted save made, whatever became of the Email
        // from before it.
        _ if left_drafts && changed && end_waiting_send(ctx, draft_id).await? => {
            return Box::pin(save_draft_action(ctx, config, c, action)).await;
        }
        // Another app scheduled the draft, whose message the server sends.
        // One left in Scheduled that nothing sends any more gives way.
        Standing::Scheduled if waits => return Err(CoreError::ScheduledElsewhere),
        // The user sent or discarded the agent's draft in another app.
        Standing::Gone if agents.is_some() => {
            drafts::take_users(ctx, config, c, draft_id, None).await?;
            return Ok(());
        }
        // Each save would leave another version behind.
        Standing::Draft if !may_leave_drafts(ctx, config.id, draft_id).await? => {
            return Err(CoreError::JmapRefused("forbidden".into()));
        }
        Standing::Draft | Standing::Scheduled | Standing::Sent | Standing::Gone => {}
    }
    // Another app may have replaced the Email with one that went out since.
    let known = (message_id.as_str(), draft_mailbox.as_str());
    if !saving
        && standing == Standing::Gone
        && existing_remote.is_some()
        && went_out_anew(ctx, config, c, draft_id, known).await?
    {
        return Err(second_send(ctx, draft_id, true).await?);
    }
    if saving
        && standing == Standing::Gone
        && let Some(gone) = &existing_remote
    {
        if !noted.is_empty() {
            // What an interrupted save adds late is known by the Message-ID.
            note_made_anew(ctx, draft_id).await?;
        } else if leave_gone(ctx, config, c, (draft_id, gone), known).await? {
            return Box::pin(save_draft_action(ctx, config, c, action)).await;
        }
    }
    let replaces = existing_remote
        .as_deref()
        .filter(|_| matches!(standing, Standing::Draft | Standing::Scheduled));
    let added = drafts::add_version(
        ctx,
        config.id,
        c,
        (action.id, draft_id),
        &drafts::Upload {
            blob_id,
            message_id: &message_id,
            drafts: &draft_mailbox,
            asks_receipt,
            if_in_state,
            earlier: noted,
            made_from,
        },
        replaces,
    )
    .await?;
    let new = match added {
        drafts::Added::Version(new) => new,
        drafts::Added::Cancelled => return Ok(()),
        drafts::Added::Apart => return Box::pin(save_draft_action(ctx, config, c, action)).await,
    };
    let remote = new.id.clone();
    if !action_is_inflight(ctx, action.id).await? {
        destroy_email_if_present(c, &remote).await?;
        return Ok(());
    }
    // A send counts the draft as the version that went out, and an agent's
    // draft gives way to it.
    let users = saving && agents.is_none();
    let place = (draft_mailbox.as_str(), users);
    // Until the version before is removed, it may have gone out. Noted before
    // the link to it goes, so that no stop loses that. What was noted above
    // stays, as this removal says nothing about it. So does this note when the
    // removal fails, though it is queued and mostly works later: the send may
    // then ask about a message that has the text here, once too often.
    let in_doubt = users && replaces.is_some() && note_made_anew(ctx, draft_id).await?;
    let before = drafts::replace_version(ctx, config, c, draft_id, new, copies, place).await?;
    let settled = match &before {
        // None when the server had no room for both, and it went before.
        Ok(Some(drafts::Before::Removed) | None) => true,
        // It went out with the text that is here.
        Ok(Some(drafts::Before::Sent)) => !changed,
        Ok(Some(drafts::Before::Gone)) | Err(_) => false,
    };
    if in_doubt && settled {
        ctx.db
            .write(move |conn| repo::actions::forget_made_anew(conn, draft_id))
            .await?;
    }
    if users
        && matches!(before, Ok(Some(drafts::Before::Gone)))
        && let Some(gone) = &existing_remote
        && leave_gone(ctx, config, c, (draft_id, gone), known).await?
    {
        // The version just added has the Message-ID of that one.
        return Box::pin(save_draft_action(ctx, config, c, action)).await;
    }
    let went_out = matches!(before, Ok(Some(drafts::Before::Sent)));
    let changed_elsewhere = match before {
        Ok(Some(drafts::Before::Sent)) => !saving || agents.is_some(),
        Ok(Some(drafts::Before::Gone)) => agents.is_some(),
        Ok(_) => false,
        // The draft is saved, and the version before it goes later. A send
        // tries again first, so no other device can send that one too.
        Err(error) if saving || matches!(error, CoreError::JmapRefused(_)) => {
            tracing::warn!(account_id = config.id, %error, "a draft's earlier version stays on the server for now");
            false
        }
        Err(error) => return Err(error),
    };
    // Since the check above the user sent or discarded the draft elsewhere.
    if changed_elsewhere
        && let Some(existing) = existing_remote.filter(|_| standing != Standing::Sent)
    {
        drafts::take_back(ctx, c, draft_id, &remote, existing.clone()).await?;
        if saving {
            drafts::take_users(ctx, config, c, draft_id, None).await?;
        } else if changed {
            return Err(changed_since_sent(ctx, config, c, draft_id, &existing).await?);
        }
    } else if went_out && saving && changed && end_waiting_send(ctx, draft_id).await? {
        // The version just added still has the Message-ID of that one.
        return Box::pin(save_draft_action(ctx, config, c, action)).await;
    }
    Ok(())
}

/// End the send of the draft that waits, as an older text of it went out from
/// another device. Returns whether there was one. The draft then has another
/// Message-ID, and has to be saved with that.
async fn end_waiting_send(ctx: &SyncCtx, draft_id: i64) -> Result<bool> {
    let ended = ctx.db.write(move |conn| {
        let tx = conn.transaction()?;
        // The save that asks runs again, so none has to follow.
        repo::actions::forget_made_anew(&tx, draft_id)?;
        let ended = repo::sent_drafts::end_waiting(&tx, draft_id)?;
        tx.commit()?;
        Ok(ended)
    });
    let ended = ended.await?;
    if let Some(send) = ended {
        crate::queue::tell_uncertain(ctx, send);
    }
    Ok(ended.is_some())
}

/// Note for the save of the draft that runs, and a send of it that waits, what
/// [`repo::actions::note_made_anew`] says. Returns whether that is new.
async fn note_made_anew(ctx: &SyncCtx, draft_id: i64) -> Result<bool> {
    ctx.db
        .write(move |conn| repo::actions::note_made_anew(conn, draft_id))
        .await
}

/// A save found that the server has the draft's Email `gone` no more: another
/// app deleted the draft, or replaced it with a version that may have gone out
/// since, with the same Message-ID. The draft gets another one, unless a send
/// of it waits, by whose Message-ID the other devices know it. That send then
/// asks before it counts such a message as this one. The draft also keeps it
/// when one is known to have gone out with it, by which the next send asks.
/// Returns whether the draft has to be saved with another Message-ID.
async fn leave_gone(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    (draft_id, gone): (i64, &str),
    known: (&str, &str),
) -> Result<bool> {
    let waits = ctx
        .db
        .read(move |conn| repo::actions::send_waits(conn, draft_id));
    if !waits.await? && went_out_anew(ctx, config, c, draft_id, known).await? {
        return Ok(false);
    }
    let gone = gone.to_owned();
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let apart = repo::messages::set_apart_unless_sending(&tx, draft_id)?;
            if !apart {
                repo::actions::note_made_anew(&tx, draft_id)?;
            } else if repo::messages::get_row(&tx, draft_id)?
                .is_some_and(|row| row.jmap_id == Some(gone))
            {
                repo::messages::forget_jmap_remote(&tx, draft_id)?;
            }
            tx.commit()?;
            Ok(apart)
        })
        .await
}

/// Whether a message with the draft's `message_id` is known to have gone out,
/// here or on the server, outside Drafts, its `mailbox`. One that only the server
/// showed is stored here. A server that can't search for it shows none.
async fn went_out_anew(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    (message_id, mailbox): (&str, &str),
) -> Result<bool> {
    let here = ctx
        .db
        .read(move |conn| repo::draft_versions::went_out(conn, draft_id));
    if here.await? {
        return Ok(true);
    }
    let sent = match sent_with(c, mailbox, message_id).await {
        Err(jmap_client::Error::Method(error)) if cannot_search(&error) => Vec::new(),
        sent => sent.map_err(client::map_error)?,
    };
    let sent = first_that_went_out(ctx, config.id, c, sent).await?;
    if let Some(sent) = &sent {
        drafts::store_sent(ctx, config, drafts::read_sent(c, sent).await?).await?;
    }
    Ok(sent.is_some())
}

/// Whether the account may take the draft out of Drafts, as the server last
/// said of that mailbox.
async fn may_leave_drafts(ctx: &SyncCtx, account_id: i64, draft_id: i64) -> Result<bool> {
    ctx.db
        .read(move |conn| {
            let drafts = repo::folders::by_jmap_role(conn, account_id, roles::DRAFTS)?;
            let drafts = drafts.map(|folder| folder.id);
            repo::rights::can_refile(conn, draft_id, drafts.as_slice(), &[])
        })
        .await
}

async fn action_is_inflight(ctx: &SyncCtx, action_id: i64) -> Result<bool> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT state='inflight' FROM pending_actions WHERE id=?1",
                    params![action_id],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false))
        })
        .await
}

pub(super) async fn send_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    if !c.supports_submission {
        return Err(crate::receive_only_error(config));
    }
    let draft_id = action.payload["draftId"]
        .as_i64()
        .ok_or_else(|| CoreError::Jmap("send action has no draftId".into()))?;
    let submission_accepted = action.payload["jmapSubmissionAccepted"]
        .as_bool()
        .unwrap_or(false);
    // Another of the user's devices may have handed this message over
    // already: it goes out only if the server shows it didn't.
    if !submission_accepted
        && action.payload["checkFirst"].as_bool() == Some(true)
        && let Some(sent) = went_out(ctx, config, c, action, draft_id).await?
    {
        // It went out from there as it was before it changed here. Of an Email
        // that isn't the draft's, only the draft's saves tell.
        let email = sent.clone();
        let pinned = action.payload["jmapPreparedEmailId"].as_str() == Some(&sent);
        let newer = ctx.db.read(move |conn| {
            let row = repo::messages::get_row(conn, draft_id)?;
            let own = pinned || row.is_some_and(|row| row.jmap_id == Some(email));
            Ok(changed_here(conn, draft_id)?
                || !own && repo::actions::may_have_newer_text(conn, draft_id)?)
        });
        if newer.await? {
            return Err(changed_since_sent(ctx, config, c, draft_id, &sent).await?);
        }
        mark_send_prepared(ctx, action, &sent).await?;
        let refused = refused::of_sent(c, &sent).await;
        refused::note_some(ctx, action.id, Some(draft_id), refused).await;
        mark_submission_accepted(ctx, action).await?;
        return finish_sent_locally(ctx, config, draft_id).await;
    }
    let remote_email =
        prepared_email(ctx, config, c, action, draft_id, submission_accepted).await?;
    let sent_mailbox =
        ensure_role_mailbox(ctx, config.id, c, roles::SENT, "Sent", Role::Sent).await?;
    let drafts =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;

    // A lost response must not cause a duplicate submission on retry, and
    // another of the user's devices may have sent the Email already: as its
    // live submission shows, or the Email having left Drafts where the
    // server deleted that submission. A cancelled one, as when the server's
    // hold was taken back, never went out. The state comes first, so a
    // submission made after these checks makes the server refuse this one.
    let state = super::held::submission_state(c).await?;
    let before = if submission_accepted {
        Default::default()
    } else {
        super::held::submitted(c, &remote_email).await?
    };
    let mut refused = Refusals::default();
    let already_submitted = if submission_accepted {
        true
    } else if let Some((_, live)) = before.live.into_iter().next() {
        refused = live.refused;
        true
    } else if let Some(all) = refused::of_earlier_try(action, &before.refused) {
        let send = (action.id, Some(draft_id));
        return Err(refused::nobody(ctx, config, c, send, &remote_email, &all).await?);
    } else {
        super::held::standing(ctx, config.id, c, &remote_email, &drafts).await? == Standing::Sent
    };
    if !already_submitted {
        let (sender_email, identity_id) = draft_sending_identity(ctx, c, draft_id).await?;
        // What came before this can outlast the device's turn to send.
        let action_id = action.id;
        if !ctx
            .db
            .read(move |conn| repo::synced_sends::may_go_out(conn, action_id, now_ms()))
            .await?
        {
            return Err(CoreError::Network("scheduled send claim expired".into()));
        }
        let known = before.refused.into_keys().collect();
        refused::note_handing_over(ctx, action, &remote_email, known).await?;
        let (mut request, create_id) = submission_request(
            c,
            &remote_email,
            identity_id,
            sent_mailbox.clone(),
            state.as_deref(),
        );
        refused::look_after(&mut request, c, &remote_email);
        let (mut response, look) = c
            .send_with_more::<EmailSubmissionSetResponse>(request)
            .await
            .map_err(map_submission_error)?;
        let created = response.created(&create_id);
        let sender_refused = matches!(
            &created,
            Err(jmap_client::Error::Set(error))
                if matches!(
                    error.error(),
                    jmap_client::core::set::SetErrorType::ForbiddenFrom
                        | jmap_client::core::set::SetErrorType::ForbiddenMailFrom
                )
        );
        if let Ok(created) = &created {
            refused = refused::said_by(&look, created.id());
        }
        let delivery = if created.is_ok() && refused.everyone {
            // It may have been for the sender.
            SenderDeliveryStatus::Unknown
        } else if created.is_ok() {
            SenderDeliveryStatus::Confirmed
        } else if sender_refused {
            SenderDeliveryStatus::Rejected
        } else {
            SenderDeliveryStatus::Unknown
        };
        if delivery != SenderDeliveryStatus::Unknown {
            let account_id = config.id;
            let email = sender_email.clone();
            let server_reply = created.as_ref().err().map(ToString::to_string);
            // Best effort: never turn an accepted submission into a retry.
            if let Err(error) = ctx
                .db
                .write(move |conn| {
                    repo::sender_identities::record_delivery(
                        conn,
                        account_id,
                        &email,
                        delivery,
                        server_reply.as_deref(),
                    )
                })
                .await
            {
                tracing::warn!(account_id, %error, "could not record sender delivery outcome");
            }
        }
        if sender_refused {
            return Err(CoreError::Jmap(format!(
                "the server refused to send as {sender_email}; add the address as a sending identity on the server, then refresh sender identities"
            )));
        }
        created.map_err(map_submission_error)?;
        if refused.everyone {
            let send = (action.id, Some(draft_id));
            return Err(refused::nobody(ctx, config, c, send, &remote_email, &refused).await?);
        }
    }
    if !submission_accepted {
        refused::note_some(ctx, action.id, Some(draft_id), refused).await;
        mark_submission_accepted(ctx, action).await?;
    }
    // The server took the message: from here it went out, whatever fails.
    file_sent_email(c, &remote_email, &sent_mailbox).await;
    finish_sent_locally(ctx, config, draft_id).await
}

/// The server's Email for the draft a send action sends: made from the
/// current local content once, then pinned, so a retry after a crash finds
/// the same EmailSubmission instead of replacing a possibly sent Email.
pub(super) async fn prepared_email(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
    draft_id: i64,
    submission_accepted: bool,
) -> Result<String> {
    let check_first = action.payload["checkFirst"].as_bool() == Some(true);
    let remote_email = if let Some(remote) = action.payload["jmapPreparedEmailId"].as_str() {
        // The user may have thrown it away on another device.
        if check_first
            && !submission_accepted
            && !super::held::is_kept(ctx, config.id, c, remote).await?
        {
            let error = CoreError::NotSent(crate::error::CHANGED_ELSEWHERE);
            // Another device's draft stays that device's.
            if action.payload["asIs"].as_bool() != Some(true) {
                return Err(leave_version(ctx, draft_id, true, error).await?);
            }
            // That device may just have saved it, and shares the new version
            // next.
            if another_in_drafts(ctx, config, c, draft_id, remote).await? {
                return Err(CoreError::Other(crate::error::NEWER_VERSION.into()));
            }
            return Err(error);
        }
        remote.to_owned()
    } else if submission_accepted {
        // Compatibility with an action persisted after confirmation by an
        // older build, before the local draft was finalized.
        ctx.db
            .read(move |conn| {
                Ok(repo::messages::get_row(conn, draft_id)?.and_then(|row| row.jmap_id))
            })
            .await?
            .ok_or_else(|| {
                CoreError::SendUncertain(
                    "submission was accepted but its prepared Email id is unavailable; check Sent"
                        .into(),
                )
            })?
    } else if let Some(remote) = uploaded_draft(ctx, config, c, action, draft_id).await? {
        // A send that checks first goes out as the server's Email of the
        // draft, the one another device would have sent. The draft is there
        // as it is here, and the server's submission state (RFC 8620
        // `ifInState`) then settles a race with that device too.
        mark_send_prepared(ctx, action, &remote).await?;
        remote
    } else {
        // First make the current local content a remote draft, then durably
        // pin the exact Email id before submission. A retry after a crash must
        // query that same EmailSubmission, never replace a possibly-sent Email.
        refuse_second_send(ctx, c, draft_id).await?;
        save_draft_action(ctx, config, c, action).await?;
        let remote = ctx
            .db
            .read(move |conn| {
                Ok(repo::messages::get_row(conn, draft_id)?.and_then(|row| row.jmap_id))
            })
            .await?
            .ok_or_else(|| CoreError::Jmap("prepared JMAP draft has no remote Email id".into()))?;
        mark_send_prepared(ctx, action, &remote).await?;
        remote
    };
    Ok(remote_email)
}

/// Whether Drafts has another Email than `email_id` with the draft's Message-ID.
async fn another_in_drafts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    email_id: &str,
) -> Result<bool> {
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, draft_id));
    let message_id = row.await?.and_then(|row| row.message_id);
    let Some(message_id) = message_id.filter(|id| !id.is_empty()) else {
        return Ok(false);
    };
    let drafts =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    let message_id = message_id.trim_matches(['<', '>', ' ']);
    let found = drafts::in_drafts_with(c, &drafts, message_id).await?;
    Ok(found.iter().any(|id| id != email_id))
}

/// Refuse to send a draft whose message went out already as a copy of it, as
/// after an upload whose answer was lost: a message here with its Message-ID
/// is no draft or waits in Scheduled, or the server has one that is no draft.
/// The server is asked only for a draft with an upload that this device knows
/// no end of.
async fn refuse_second_send(ctx: &SyncCtx, c: &ConnectedClient, draft_id: i64) -> Result<()> {
    let (mut sent, unsure) = ctx
        .db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, draft_id)?;
            let noted = repo::draft_versions::noted_imports(conn, draft_id)?;
            let unsure = row.filter(|row| row.jmap_id.is_none() || !noted.is_empty());
            Ok((
                repo::draft_versions::went_out(conn, draft_id)?,
                unsure.and_then(|row| row.message_id),
            ))
        })
        .await?;
    if !sent && let Some(message_id) = unsure.filter(|id| !id.is_empty()) {
        let filter = jmap_client::core::query::Filter::and([
            jmap_client::email::query::Filter::not_keyword("$draft"),
            jmap_client::email::query::Filter::header(
                "Message-ID",
                Some(format!("<{message_id}>")),
            ),
        ]);
        sent = match c.email_query(filter).await {
            Ok(found) => !found.ids().is_empty(),
            // A server that can't search for it shows nothing against it.
            Err(jmap_client::Error::Method(error)) if cannot_search(&error) => false,
            Err(error) => return Err(client::map_error(error)),
        };
    }
    if sent {
        return Err(second_send(ctx, draft_id, false).await?);
    }
    Ok(())
}

/// The Emails with this Message-ID that are no drafts, and not only in Drafts.
async fn sent_with(
    c: &ConnectedClient,
    drafts: &str,
    message_id: &str,
) -> jmap_client::Result<Vec<String>> {
    let filter = jmap_client::core::query::Filter::and([
        jmap_client::email::query::Filter::in_mailbox_other_than([drafts]),
        jmap_client::email::query::Filter::not_keyword("$draft"),
        jmap_client::email::query::Filter::header("Message-ID", Some(format!("<{message_id}>"))),
    ]);
    Ok(c.email_query(filter).await?.ids().to_vec())
}

/// The first of `emails`, which left Drafts, that somebody may have got. One that
/// the server refused to everyone never went out.
async fn first_that_went_out(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    emails: Vec<String>,
) -> Result<Option<String>> {
    for email in emails {
        if !refused::never_went_out(ctx, account_id, c, &email).await? {
            return Ok(Some(email));
        }
    }
    Ok(None)
}

/// Whether the server can't search for a Message-ID.
fn cannot_search(error: &MethodError) -> bool {
    matches!(
        error.error(),
        MethodErrorType::UnsupportedFilter | MethodErrorType::InvalidArguments
    )
}

/// What a send of the draft ends with when a copy of it went out already. The
/// draft becomes a message of its own, so that the user, who may have written
/// something else in it, can send it all the same. It lets go of its Email if
/// that is the copy that `went_out`.
async fn second_send(ctx: &SyncCtx, draft_id: i64, went_out: bool) -> Result<CoreError> {
    let question = CoreError::SendUncertain(crate::error::SENT_ALREADY.into());
    leave_version(ctx, draft_id, went_out, question).await
}

/// End the send of the draft with `error`, and make the draft a message of its
/// own, beside what the server has with its Message-ID. With `unlink` its Email
/// isn't the draft's any more. Without, the next save replaces that one, and no
/// sync before it brings the Message-ID back. Returns `error`.
async fn leave_version(
    ctx: &SyncCtx,
    draft_id: i64,
    unlink: bool,
    error: CoreError,
) -> Result<CoreError> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            leave(&tx, draft_id, unlink, &error)?;
            tx.commit()?;
            Ok(error)
        })
        .await
}

/// What [`leave_version`] writes.
pub(super) fn leave(
    conn: &rusqlite::Connection,
    draft_id: i64,
    unlink: bool,
    error: &CoreError,
) -> Result<()> {
    repo::actions::end_sends(conn, draft_id, error)?;
    conn.execute(
        "UPDATE messages SET message_id = NULL WHERE id = ?1 AND is_draft = 1",
        params![draft_id],
    )?;
    if unlink {
        repo::messages::forget_jmap_remote(conn, draft_id)?;
    } else {
        conn.execute(
            "UPDATE messages SET internal_date = NULL WHERE id = ?1 AND is_draft = 1",
            params![draft_id],
        )?;
    }
    repo::draft_versions::forget_import(conn, draft_id)
}

/// What a send ends with when Email `sent` of the draft went out from another
/// device and the text changed here since: the question of [`second_send`],
/// which sends the user to Sent. A sync that came by while the send waited left
/// the Email to the draft, and no later one would read it again. So it is read
/// before the draft lets go of it, as a failure then leaves all for the next
/// try. One after that must not lead to another try, which wouldn't ask.
async fn changed_since_sent(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    sent: &str,
) -> Result<CoreError> {
    let emails = drafts::read_sent(c, sent).await?;
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, draft_id));
    // Another app may have sent it as an Email of its own.
    let own = row
        .await?
        .is_some_and(|row| row.jmap_id.as_deref() == Some(sent));
    let question = second_send(ctx, draft_id, own).await?;
    if let Err(error) = drafts::store_sent(ctx, config, emails).await {
        tracing::warn!(account_id = config.id, %error, "a draft's sent version doesn't show here yet");
    }
    Ok(question)
}

/// The server's Email of a draft whose send checks first, when it holds the
/// draft as it is here: no upload of it waits or failed. The send ends when the
/// Email is gone or in Trash. The user may have changed the message on another
/// device, or thrown it away there, and what went out can't be taken back.
async fn uploaded_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
    draft_id: i64,
) -> Result<Option<String>> {
    if action.payload["checkFirst"].as_bool() != Some(true) {
        return Ok(None);
    }
    let (uploaded, newer) = ctx
        .db
        .read(move |conn| {
            // One that stopped may have replaced the Email itself.
            if !repo::draft_versions::noted_imports(conn, draft_id)?.is_empty() {
                return Ok((None, false));
            }
            Ok((
                repo::messages::get_row(conn, draft_id)?.and_then(|row| row.jmap_id),
                repo::actions::draft_upload_waiting(conn, draft_id)?
                    || changed_here(conn, draft_id)?,
            ))
        })
        .await?;
    let Some(email) = uploaded else {
        return Ok(None);
    };
    if !super::held::is_kept(ctx, config.id, c, &email).await? {
        let error = CoreError::NotSent(crate::error::CHANGED_ELSEWHERE);
        return Err(leave_version(ctx, draft_id, true, error).await?);
    }
    Ok((!newer).then_some(email))
}

/// Whether the message of draft `draft_id` went out already, from another of
/// the user's devices: the Email that shows it did. Every device submits a
/// message with its Email moved out of Drafts and no longer a draft, so the
/// Email the draft shares with the other devices shows a submission or has
/// left Drafts, or another Email of the message's Message-ID is outside
/// Drafts and no draft. A server that can't search for that leaves it
/// unknown, and the send ends as one that may have gone out.
async fn went_out(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
    draft_id: i64,
) -> Result<Option<String>> {
    let action_id = action.id;
    let pinned = action.payload["jmapPreparedEmailId"]
        .as_str()
        .map(str::to_owned);
    let (message_id, shared, local) = ctx
        .db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, draft_id)?;
            let shared =
                repo::synced_sends::by_action(conn, action_id)?.and_then(|send| send.draft_ref);
            Ok((
                row.as_ref().and_then(|row| row.message_id.clone()),
                shared,
                row.and_then(|row| row.jmap_id),
            ))
        })
        .await?;
    let drafts =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    // The Email this send was made for, the one its schedule shares, and
    // the draft's own.
    let mut emails: Vec<String> = Vec::new();
    for email in [pinned, shared, local].into_iter().flatten() {
        if !emails.contains(&email) {
            emails.push(email);
        }
    }
    for email in emails {
        if super::held::live_submission(c, &email).await?.is_some()
            || super::held::standing(ctx, config.id, c, &email, &drafts).await? == Standing::Sent
        {
            return Ok(Some(email));
        }
    }
    let unknown = |why: String| {
        CoreError::SendUncertain(format!(
            "another of your devices may have sent this message already, and the mail server can't show whether it did ({why})"
        ))
    };
    let message_id = message_id
        .as_deref()
        .map(|id| id.trim_matches(['<', '>', ' ']))
        .filter(|id| !id.is_empty())
        .ok_or_else(|| unknown("the draft has no Message-ID".into()))?
        .to_owned();
    let found = match sent_with(c, &drafts, &message_id).await {
        Err(jmap_client::Error::Method(error)) if cannot_search(&error) => {
            return Err(unknown(error.to_string()));
        }
        found => found.map_err(client::map_error)?,
    };
    first_that_went_out(ctx, config.id, c, found).await
}

/// The sender of a draft and the server's identity that sends as it.
pub(super) async fn draft_sending_identity(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    draft_id: i64,
) -> Result<(String, String)> {
    let sender_email = ctx
        .db
        .read(move |conn| Ok(repo::messages::detail(conn, draft_id)?.from.email))
        .await?;
    let identity_id = sending_identity(c, &sender_email).await?;
    Ok((sender_email, identity_id))
}

/// Show a draft the server sent as sent: in Sent, no longer a draft.
pub(super) async fn finish_sent_locally(
    ctx: &SyncCtx,
    config: &AccountConfig,
    draft_id: i64,
) -> Result<()> {
    let sent_folder_id = ctx
        .db
        .read({
            let account_id = config.id;
            move |conn| {
                Ok(repo::folders::by_jmap_role(conn, account_id, roles::SENT)?
                    .map(|folder| folder.id))
            }
        })
        .await?
        .ok_or_else(|| CoreError::Jmap("local Sent mailbox projection is missing".into()))?;
    let account_id = config.id;
    let sent_at = now_ms();
    let (thread_id, staged_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE messages SET is_draft=0,is_outgoing=1,is_read=1,
                  folder_id=?2,date=?3 WHERE id=?1",
                params![draft_id, sent_folder_id, sent_at],
            )?;
            repo::gmail::set_message_folders(&tx, draft_id, &[sent_folder_id])?;
            tx.execute(
                "DELETE FROM drafts_meta WHERE message_id=?1",
                params![draft_id],
            )?;
            repo::messages::read_sent_draft_again(&tx, draft_id)?;
            let staged_paths = repo::messages::take_draft_attachment_paths(&tx, draft_id)?;
            let thread_id = repo::messages::get_row(&tx, draft_id)?.and_then(|row| row.thread_id);
            if let Some(thread_id) = thread_id {
                repo::threads::recompute(&tx, thread_id)?;
            }
            repo::search::index_message(&tx, draft_id)?;
            repo::contacts::record_sent_recipients(&tx, account_id, draft_id, sent_at)?;
            tx.commit()?;
            Ok((thread_id, staged_paths))
        })
        .await?;
    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    if let Some(thread_id) = thread_id {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread_id],
        });
    }
    Ok(())
}

pub(super) async fn ensure_role_mailbox(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    local_role: &'static str,
    name: &'static str,
    jmap_role: Role,
) -> Result<String> {
    if let Some(remote) = ctx
        .db
        .read(move |conn| {
            Ok(repo::folders::by_jmap_role(conn, account_id, local_role)?
                .and_then(|folder| folder.jmap_id))
        })
        .await?
    {
        return Ok(remote);
    }
    let mailbox = c
        .mailbox_create(name, None::<String>, jmap_role)
        .await
        .map_err(client::map_error)?;
    let remote = mailbox
        .id()
        .ok_or_else(|| CoreError::Jmap(format!("Mailbox/set returned no id for {name}")))?
        .to_owned();
    ctx.db
        .write(move |conn| {
            keep_mailbox(conn, account_id, &mailbox, name, Some(local_role)).map(|_| ())
        })
        .await?;
    Ok(remote)
}

/// The server's sending identity for `sender_email`.
async fn sending_identity(c: &ConnectedClient, sender_email: &str) -> Result<String> {
    let mut identity_request = c.request();
    identity_request.get_identity().account_id(&c.account_id);
    let identities = c
        .send_single::<IdentityGetResponse>(identity_request)
        .await
        .map_err(client::map_error)?
        .take_list();
    // RFC 8621 §6: an exact identity is more specific than `*@domain`.
    identities
        .iter()
        .filter(|identity| {
            identity
                .email()
                .is_some_and(|email| identity_matches(email, sender_email))
        })
        .min_by_key(|identity| {
            identity
                .email()
                .is_some_and(|email| email.starts_with("*@"))
        })
        .and_then(|identity| identity.id())
        .map(str::to_owned)
        .ok_or_else(|| {
            CoreError::Jmap(format!(
                "server has no JMAP sending identity for {sender_email}"
            ))
        })
}

/// Send an agreed read receipt as an Email the server submits and then
/// destroys, so no copy of it stays in Sent.
async fn send_read_receipt(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    if !action.payload["send"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    // An account that stopped sending after the answer sends no receipt.
    if !c.supports_submission {
        tracing::info!(
            account_id = config.id,
            message_id,
            "read receipt not sent: the account only receives mail"
        );
        return Ok(());
    }
    let user_agreed = action.payload["userAgreed"].as_bool().unwrap_or(false);
    let Some(receipt) =
        crate::read_receipts::prepare(ctx, config.id, message_id, user_agreed).await?
    else {
        return Ok(());
    };
    let identity_id = sending_identity(c, &receipt.from.email).await?;
    let sent_mailbox =
        ensure_role_mailbox(ctx, config.id, c, roles::SENT, "Sent", Role::Sent).await?;
    let mut uploaded = c
        .upload(receipt.raw, "message/rfc822")
        .await
        .map_err(client::map_error)?;
    let mut request = c.request();
    let import = request
        .import_email()
        .account_id(&c.account_id)
        .email(uploaded.take_blob_id())
        .mailbox_ids([sent_mailbox])
        .keywords(["$seen"])
        .received_at(now_ms() / 1000);
    let create_id = import.create_id();
    let email_id = c
        .send_single::<EmailImportResponse>(request)
        .await
        .map_err(client::map_error)?
        .created(&create_id)
        .map_err(client::map_error)?
        .id()
        .ok_or_else(|| CoreError::Jmap("Email/import returned no id".into()))?
        .to_owned();
    let mut request = c.request();
    let set = request.set_email_submission().account_id(&c.account_id);
    let create_id = set
        .create()
        .email_id(&email_id)
        .identity_id(identity_id)
        .create_id()
        .unwrap_or_else(|| "c0".into());
    set.arguments().on_success_destroy_email(&create_id);
    let submitted = c
        .send_single::<EmailSubmissionSetResponse>(request)
        .await
        .map_err(map_submission_error)
        .and_then(|mut response| {
            response
                .created(&create_id)
                .map(drop)
                .map_err(map_submission_error)
        });
    if submitted.is_err() {
        // Nothing went out: leave no unsent receipt in Sent.
        destroy_email_if_present(c, &email_id).await?;
    }
    submitted
}

fn submission_request<'a>(
    c: &'a ConnectedClient,
    remote_email: &str,
    identity_id: String,
    sent_mailbox: String,
    if_in_state: Option<&str>,
) -> (jmap_client::core::request::Request<'a>, String) {
    let mut request = c.request();
    let set = request.set_email_submission().account_id(&c.account_id);
    if let Some(state) = if_in_state {
        set.if_in_state(state);
    }
    let create_id = set
        .create()
        .email_id(remote_email)
        .identity_id(identity_id)
        .create_id()
        .unwrap_or_else(|| "c0".into());
    set.arguments()
        .on_success_update_email(&create_id)
        .mailbox_ids([sent_mailbox])
        .keyword("$draft", false)
        .keyword("$seen", true);
    (request, create_id)
}

/// File a sent Email in Sent, no longer a draft, as its submission asked
/// the server to (`onSuccessUpdateEmail`), for a server that didn't. The
/// message went out either way, so a failure here is only logged, never
/// one of the send: the next sync shows the Email where the server keeps
/// it.
pub(super) async fn file_sent_email(c: &ConnectedClient, remote_email: &str, sent_mailbox: &str) {
    let request = filing_request(c, remote_email, sent_mailbox);
    let filed = match c.send_single::<EmailSetResponse>(request).await {
        Ok(mut response) => match response.updated(remote_email) {
            Ok(_) => Ok(()),
            Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => Ok(()),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    if let Err(error) = filed {
        tracing::warn!(email_id = remote_email, %error, "could not file a sent message in Sent");
    }
}

/// The Email/set that files Email `remote_email` in Sent, no longer a draft.
pub(super) fn filing_request<'a>(
    c: &'a ConnectedClient,
    remote_email: &str,
    sent_mailbox: &str,
) -> jmap_client::core::request::Request<'a> {
    let mut request = c.request();
    request
        .set_email()
        .account_id(&c.account_id)
        .update(remote_email)
        .mailbox_ids([sent_mailbox])
        .keyword("$draft", false)
        .keyword("$seen", true);
    request
}

pub(super) fn identity_matches(identity: &str, from: &str) -> bool {
    if identity.eq_ignore_ascii_case(from) {
        return true;
    }
    let Some((identity_local, identity_domain)) = identity.rsplit_once('@') else {
        return false;
    };
    let Some((_, from_domain)) = from.rsplit_once('@') else {
        return false;
    };
    identity_local == "*" && identity_domain.eq_ignore_ascii_case(from_domain)
}

pub(super) fn map_submission_error(error: jmap_client::Error) -> CoreError {
    let error = match error {
        jmap_client::Error::Transport(error) => jmap_client::Error::Transport(error.without_url()),
        error => error,
    };
    let uncertain = match &error {
        // Nothing went out without a connection.
        jmap_client::Error::Transport(error) => !error.is_connect(),
        jmap_client::Error::Parse(_) => true,
        jmap_client::Error::Internal(_) => true,
        jmap_client::Error::Problem(problem) => {
            problem.status().is_some_and(|status| status >= 500)
        }
        _ => false,
    };
    if uncertain {
        CoreError::SendUncertain(format!(
            "the server may have accepted the message, but confirmation was lost ({}); check Sent before retrying",
            client::shown(&error)
        ))
    } else {
        client::map_error(error)
    }
}

async fn mark_send_prepared(
    ctx: &SyncCtx,
    action: &repo::actions::PendingAction,
    remote_email: &str,
) -> Result<()> {
    let action_id = action.id;
    let remote_email = remote_email.to_owned();
    ctx.db
        .write(move |conn| {
            let mut current = repo::actions::get(conn, action_id)?
                .ok_or_else(|| CoreError::NotFound(format!("action {action_id}")))?;
            current.payload["jmapPreparedEmailId"] = serde_json::Value::String(remote_email);
            repo::actions::set_payload(conn, action_id, &current.payload)
        })
        .await
}

pub(super) async fn mark_submission_accepted(
    ctx: &SyncCtx,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let action_id = action.id;
    ctx.db
        .write(move |conn| {
            let mut current = repo::actions::get(conn, action_id)?
                .ok_or_else(|| CoreError::NotFound(format!("action {action_id}")))?;
            current.payload["jmapSubmissionAccepted"] = serde_json::Value::Bool(true);
            repo::actions::set_payload(conn, action_id, &current.payload)
        })
        .await
        .map_err(|error| {
            CoreError::SendUncertain(format!(
                "submission succeeded but its local confirmation could not be saved ({error}); check Sent before retrying"
            ))
        })
}

async fn body_actor(ctx: SyncCtx, config: AccountConfig, mut rx: mpsc::Receiver<PriorityFetchCmd>) {
    let mut session = None;
    while let Some(command) = rx.recv().await {
        match command {
            PriorityFetchCmd::Body(message_id) => {
                let fetch = fetch_body(&ctx, &config, &mut session, message_id);
                let mut fetched = large_step(fetch).await;
                if fetched.is_ok() {
                    if body_failures::still_claimed(&ctx, vec![message_id])
                        .await
                        .is_empty()
                    {
                        continue;
                    }
                    let fetch = fetch_body(&ctx, &config, &mut session, message_id);
                    fetched = large_step(fetch).await;
                }
                let failure = match fetched {
                    Ok(()) => BodyFailure::Failed,
                    Err(error) => {
                        session = None;
                        tracing::warn!(account_id=config.id, message_id, error=%error, "JMAP body fetch failed");
                        BodyFailure::of(&error)
                    }
                };
                body_failures::release_all(&ctx, config.id, [message_id], failure).await;
            }
            PriorityFetchCmd::Attachment {
                attachment_id,
                mut complete,
            } => {
                let fetch = fetch_attachment(&ctx, &config, &mut session, attachment_id);
                // One nobody waits for anymore makes way for the next.
                let fetched = tokio::select! {
                    fetched = large_step(fetch) => fetched,
                    () = complete.closed() => continue,
                };
                let result = fetched.map_err(|error| {
                    session = None;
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
                let search = search_server(&ctx, &config, &mut session, &tree, &cursor, limit);
                let result = large_step(search).await.map_err(|error| {
                    session = None;
                    error.to_string()
                });
                let _ = complete.send(result);
            }
        }
    }
}

/// Searches the account's mail on its JMAP server for `tree` from `cursor`:
/// the newest `limit` emails it finds that aren't kept here, which are
/// fetched as their headers and kept, and the ones kept here already that it
/// passes. Their bodies come when opened.
async fn search_server(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<ConnectedClient>,
    tree: &crate::search::Expr,
    cursor: &ServerSearchCursor,
    limit: usize,
) -> Result<ServerHits> {
    use crate::search::server::{JmapSearch, jmap};
    let account_id = config.id;
    let (folders, archived) = ctx
        .db
        .read(move |conn| {
            let folders = repo::folders::list(conn, Some(account_id))?;
            Ok((folders, repo::folders::archived(conn, account_id)?))
        })
        .await?;
    let mut mailboxes = HashMap::<_, Vec<_>>::new();
    for folder in &folders {
        let role = folder.role.as_deref();
        let role = role.or(archived.contains(&folder.id).then_some(roles::ARCHIVE));
        if let (Some(role), Some(id)) = (role, folder.jmap_id.clone()) {
            mailboxes.entry(role).or_default().push(id);
        }
    }
    let filter = match jmap(tree, &mailboxes) {
        JmapSearch::Nothing => {
            return Ok(ServerHits {
                message_ids: Vec::new(),
                next: None,
            });
        }
        JmapSearch::Filter(filter) => filter,
    };
    let c = body_session(ctx, config, session).await?;
    // The server's results a page at a time, until a page of them isn't kept
    // here or they end.
    let mut position = cursor.position;
    let mut ids = Vec::new();
    let mut missing = Vec::new();
    let mut more = true;
    for _ in 0..SERVER_SEARCH_PAGES {
        let at = i32::try_from(position)
            .map_err(|_| CoreError::Jmap("the search went past its last result".into()))?;
        let mut request = c.request();
        let query = request
            .query_email()
            .account_id(&c.account_id)
            .position(at)
            .limit(limit)
            .sort([jmap_client::email::query::Comparator::received_at().descending()]);
        if let Some(filter) = filter.clone() {
            query.filter(filter);
        }
        let mut response: QueryResponse =
            c.send_single(request).await.map_err(client::map_error)?;
        // A server whose most is fewer gives that many and says so.
        let page = response.limit().map_or(limit, |most| most.min(limit));
        let batch = response.take_ids();
        position += batch.len() as u64;
        let ended = batch.is_empty() || batch.len() < page;
        let wanted = batch.clone();
        missing.extend(
            ctx.db
                .read(move |conn| {
                    let mut missing = Vec::new();
                    for id in wanted {
                        if repo::messages::by_jmap_id(conn, account_id, &id)?.is_none() {
                            missing.push(id);
                        }
                    }
                    Ok(missing)
                })
                .await?,
        );
        ids.extend(batch);
        if ended {
            more = false;
            break;
        }
        if missing.len() >= limit {
            break;
        }
    }
    for chunk in missing.chunks(max_objects_in_get(c).max(1)) {
        let asked = Some(ctx.jmap_sends.so_far());
        let (emails, _) = fetch_headers(c, chunk, &[])
            .await
            .map_err(client::map_error)?;
        // Found mail notifies of nothing, whenever it arrived, and rules
        // leave it as it is.
        let page = Page { emails, asked };
        persist_emails(ctx, config, page, false, None, i64::MAX, None).await?;
    }
    let message_ids = ctx
        .db
        .read(move |conn| {
            let mut message_ids = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(row) = repo::messages::by_jmap_id(conn, account_id, id)? {
                    message_ids.push(row.id);
                }
            }
            Ok(message_ids)
        })
        .await?;
    Ok(ServerHits {
        message_ids,
        next: more.then(|| ServerSearchCursor {
            position,
            ..ServerSearchCursor::default()
        }),
    })
}

/// The body worker's session: connected when first needed, and again after a
/// failure or once the server reports a changed Session.
async fn body_session<'a>(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &'a mut Option<ConnectedClient>,
) -> Result<&'a ConnectedClient> {
    if session
        .as_ref()
        .is_none_or(ConnectedClient::session_changed)
    {
        *session = Some(connect(ctx, config).await?);
    }
    Ok(session.as_ref().expect("the session was connected above"))
}

async fn fetch_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<ConnectedClient>,
    message_id: i64,
) -> Result<()> {
    let connection = BodyConnection::Own(session);
    fetch_body_over(ctx, config, connection, message_id, BodyFetch::Open).await
}

/// The session a body comes over: the body fetcher's own, opened when it
/// is needed, or the one a sync is using.
enum BodyConnection<'a> {
    Own(&'a mut Option<ConnectedClient>),
    Shared(&'a ConnectedClient),
}

async fn fetch_body_over(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connection: BodyConnection<'_>,
    message_id: i64,
    fetch: BodyFetch,
) -> Result<()> {
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("message {message_id}")))?;
    if row.body_state == "cached" {
        return Ok(());
    }
    let remote_id = row
        .jmap_id
        .ok_or_else(|| CoreError::NotFound("JMAP message id".into()))?;
    let expected_blob = row
        .jmap_blob_id
        .ok_or_else(|| CoreError::NotFound("JMAP blob id".into()))?;
    if row.size.is_some_and(|size| {
        size < 0 || usize::try_from(size).map_or(true, |size| size > MAX_JMAP_MESSAGE_BYTES)
    }) {
        return Err(CoreError::Jmap(format!(
            "message exceeds the {} MiB local safety limit",
            MAX_JMAP_MESSAGE_BYTES / (1024 * 1024)
        )));
    }
    let connected = match connection {
        BodyConnection::Own(session) => body_session(ctx, config, session).await?,
        BodyConnection::Shared(connected) => connected,
    };
    let raw = match fetch {
        BodyFetch::Background => download_ahead(connected, &expected_blob).await?,
        BodyFetch::Open | BodyFetch::Refresh => {
            download_message_bounded(connected, &expected_blob).await?
        }
    };
    let parsed = crate::mime::parse_message(&raw)?;
    let calendar_events = crate::sync::ingest::calendar_parts(&parsed);
    let path = crate::mail_files::write(
        &ctx.paths,
        config.id,
        &format!("{message_id}.jmap.eml"),
        &raw,
        "JMAP message cache",
    )
    .await?;
    let path_string = path.to_string_lossy().into_owned();
    let guarded_remote = remote_id.clone();
    let guarded_blob = expected_blob.clone();
    let (persisted, thread_ids, fresh) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let current = repo::messages::get_row(&tx, message_id)?;
            let valid = current.as_ref().is_some_and(|current| {
                current.jmap_id.as_deref() == Some(&guarded_remote)
                    && current.jmap_blob_id.as_deref() == Some(&guarded_blob)
            });
            if !valid {
                return Ok((false, Vec::new(), None));
            }
            let mut thread_ids =
                crate::sync::ingest::store_body(&tx, message_id, &path_string, &parsed)?;
            // Rules that waited for this body go on (#238).
            let fresh = crate::rules::resume(&tx, message_id)?
                .filter(|resumed| resumed.announced)
                .map(|resumed| resumed.thread_id);
            if let Some(thread_id) = current.and_then(|row| row.thread_id) {
                repo::threads::recompute(&tx, thread_id)?;
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            tx.commit()?;
            Ok((true, thread_ids, fresh))
        })
        .await?;
    if !persisted {
        let _ = tokio::fs::remove_file(path).await;
        return Ok(());
    }
    crate::sync::ingest::store_calendar_events(
        ctx,
        config.id,
        vec![(message_id, calendar_events)],
        crate::sync::ingest::Arrival::Received,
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
    Ok(())
}

/// A message or one of its parts that comes ahead of time. It ends after
/// `c.timeout`, however much of it came, as the account's sync waits
/// for it (#1701).
async fn download_ahead(c: &ConnectedClient, blob_id: &str) -> Result<Vec<u8>> {
    tokio::time::timeout(c.timeout, download_message_bounded(c, blob_id))
        .await
        .map_err(|_| {
            CoreError::Network("JMAP message download took too long ahead of time".into())
        })?
}

/// What a download that the server turned down says before the HTTP status.
pub(crate) const DOWNLOAD_REFUSED: &str = "JMAP message download returned HTTP ";

/// A message or one of its parts that somebody or a rule waits for, or that
/// is saved, moved or edited. It comes for as long as its data does, and ends
/// when the server is silent for `c.timeout` (#1701).
pub(crate) async fn download_message_bounded(
    c: &ConnectedClient,
    blob_id: &str,
) -> Result<Vec<u8>> {
    use reqwest::header::CONTENT_LENGTH;

    let url = c.blob_url(blob_id, "message.eml", "message/rfc822");
    let failed = |error| {
        CoreError::Network(format!(
            "JMAP message download failed: {}",
            client::transport_failure(error)
        ))
    };
    let silent = |_| {
        CoreError::Network("JMAP message download failed: the server did not answer in time".into())
    };
    let mut response = tokio::time::timeout(c.timeout, c.get_large(url).send())
        .await
        .map_err(silent)?
        .map_err(failed)?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403) {
        return Err(CoreError::Auth(
            "JMAP rejected credentials while downloading the message".into(),
        ));
    }
    if !status.is_success() {
        return Err(CoreError::Jmap(format!("{DOWNLOAD_REFUSED}{status}")));
    }
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|size| size > MAX_JMAP_MESSAGE_BYTES)
    {
        return Err(CoreError::Jmap(format!(
            "message exceeds the {} MiB local safety limit",
            MAX_JMAP_MESSAGE_BYTES / (1024 * 1024)
        )));
    }
    let mut bytes = Vec::new();
    // It goes on for as long as data keeps coming.
    while let Some(chunk) = tokio::time::timeout(c.timeout, response.chunk())
        .await
        .map_err(silent)?
        .map_err(failed)?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_JMAP_MESSAGE_BYTES {
            return Err(CoreError::Jmap(format!(
                "message exceeds the {} MiB local safety limit",
                MAX_JMAP_MESSAGE_BYTES / (1024 * 1024)
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch_attachment(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Option<ConnectedClient>,
    attachment_id: i64,
) -> Result<Vec<u8>> {
    let (message_id, part_id, raw_path, blob_id) = ctx
        .db
        .read(move |conn| {
            conn.query_row(
                "SELECT a.message_id,a.part_id,m.raw_path,a.jmap_blob_id FROM attachments a
                 JOIN messages m ON m.id=a.message_id WHERE a.id=?1",
                params![attachment_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .map_err(Into::into)
        })
        .await?;
    if let Some(blob) = blob_id {
        let connected = body_session(ctx, config, session).await?;
        return download_message_bounded(connected, &blob).await;
    }
    let part_id = part_id.ok_or_else(|| CoreError::NotFound("attachment MIME part".into()))?;
    let cached = match raw_path {
        Some(path) => crate::file_io::read(path, MAX_JMAP_MESSAGE_BYTES, "cached JMAP message")
            .await
            .ok(),
        None => None,
    };
    let raw = match cached {
        Some(raw) => raw,
        None => {
            fetch_body(ctx, config, session, message_id).await?;
            let path = ctx
                .db
                .read(move |conn| {
                    repo::messages::get_row(conn, message_id)?
                        .and_then(|row| row.raw_path)
                        .ok_or_else(|| CoreError::NotFound("cached JMAP MIME message".into()))
                })
                .await?;
            crate::file_io::read(path, MAX_JMAP_MESSAGE_BYTES, "cached JMAP message").await?
        }
    };
    crate::mime::extract_attachment(&raw, &part_id).map(|(bytes, _)| bytes)
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod sync_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_paths_preserve_hierarchy_and_reject_cycles() {
        let hierarchy = HashMap::from([
            ("root".into(), ("Projects".into(), None)),
            ("child".into(), ("Release".into(), Some("root".into()))),
            ("cycle-a".into(), ("A".into(), Some("cycle-b".into()))),
            ("cycle-b".into(), ("B".into(), Some("cycle-a".into()))),
        ]);
        assert_eq!(
            mailbox_path("child", &hierarchy).unwrap(),
            "Projects / Release"
        );
        assert!(mailbox_path("cycle-a", &hierarchy).is_err());
        assert_eq!(mailbox_path("missing", &hierarchy).unwrap(), "Mailbox");
    }

    #[test]
    fn sending_identity_must_match_exactly_or_by_wildcard_domain() {
        assert!(identity_matches("Me@Example.test", "me@example.test"));
        assert!(identity_matches("*@example.test", "alias@EXAMPLE.TEST"));
        assert!(!identity_matches("other@example.test", "me@example.test"));
        assert!(!identity_matches("*@other.test", "me@example.test"));
    }

    #[test]
    fn ambiguous_submission_failures_are_never_automatically_retried() {
        assert!(matches!(
            map_submission_error(jmap_client::Error::Internal("lost response".into())),
            CoreError::SendUncertain(_)
        ));
        assert!(matches!(
            map_submission_error(jmap_client::Error::Server("rejected".into())),
            CoreError::Jmap(_)
        ));
        // A refusal with a reason leaves it open when the server failed.
        let refused = |status| {
            use jmap_client::core::error::{ProblemDetails, ProblemType};
            let kind = ProblemType::Other("about:blank".into());
            let detail = Some("The queue is broken".into());
            map_submission_error(
                ProblemDetails::new(kind, Some(status), None, detail, None, None).into(),
            )
        };
        let error = refused(500);
        assert!(matches!(error, CoreError::SendUncertain(_)), "{error:?}");
        assert!(error.to_string().contains("The queue is broken"));
        assert!(matches!(refused(400), CoreError::Jmap(_)));
    }

    /// Nothing went out when no connection came about. One that ends without
    /// an answer leaves it open.
    #[tokio::test]
    async fn a_submission_without_a_connection_is_not_uncertain() {
        let http = crate::net::tls::client_builder().build().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jmap/", listener.local_addr().unwrap());
        let (error, _) = tokio::join!(http.post(&url).send(), async {
            drop(listener.accept().await.unwrap());
        });
        assert!(matches!(
            map_submission_error(jmap_client::Error::Transport(error.unwrap_err())),
            CoreError::SendUncertain(_)
        ));
        let (port, _port_in_use) = crate::net::closed_loopback_port();
        let url = format!("http://127.0.0.1:{port}/jmap/");
        let error = http.post(&url).send().await.unwrap_err();
        let error = map_submission_error(jmap_client::Error::Transport(error));
        assert!(!matches!(error, CoreError::SendUncertain(_)), "{error}");
    }

    #[tokio::test]
    async fn submission_updates_are_keyed_by_creation_reference() {
        let (origin, server) = crate::jmap::client::tests::session_server(true).await;
        let connected = crate::jmap::client::connect_with(
            "me@example.test",
            "me@example.test",
            "app-password",
            &origin,
            None,
        )
        .await
        .unwrap();
        server.await.unwrap();
        let (request, create_id) = submission_request(
            &connected,
            "email-1",
            "identity-1".into(),
            "sent-1".into(),
            None,
        );
        let json = serde_json::to_value(request).unwrap();
        let updates = json["methodCalls"][0][1]["onSuccessUpdateEmail"]
            .as_object()
            .unwrap();
        assert!(updates.contains_key(&format!("#{create_id}")));
        assert!(!updates.contains_key("email-1"));
    }
}

#[cfg(test)]
mod attachment_metadata_tests {
    use super::*;
    #[test]
    fn attachment_listing_preserves_identity_and_invalidates_changed_blobs() {
        let db = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&db);
        db.execute("INSERT INTO messages(id,account_id,folder_id,subject,from_addr,date) VALUES(99,1,1,'File metadata','sender@test.dev',0)",[]).unwrap();
        let parts:Vec<jmap_client::email::EmailBodyPart>=serde_json::from_value(serde_json::json!([{"partId":"2","blobId":"blob1","name":"notes.txt","type":"text/plain","size":12,"disposition":"attachment"}])).unwrap();
        persist_attachment_parts(&db, 99, &parts).unwrap();
        let id: i64 = db
            .query_row("SELECT id FROM attachments WHERE message_id=99", [], |r| {
                r.get(0)
            })
            .unwrap();
        db.execute(
            "UPDATE attachments SET file_path='/private/cached' WHERE id=?1",
            [id],
        )
        .unwrap();
        persist_attachment_parts(&db, 99, &parts).unwrap();
        let same: (i64, String) = db
            .query_row(
                "SELECT id,file_path FROM attachments WHERE message_id=99",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(same, (id, "/private/cached".into()));
        persist_attachment_parts(&db, 99, &[]).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM attachment_files_fts WHERE rowid=?1",
                [id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
}
