//! Searching a Microsoft Graph mailbox for mail this device doesn't keep.
//! What it finds comes with its immutable ID, as in the sync, so the sync
//! knows it from then on, wherever it moves.

use super::{
    Mailbox, Place, Stored, body_client, deliver, delivered, graph_folders, graph_known,
    keep_history, publish, store_new,
};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::exchange::mail::Item;
use crate::graph::mail::{Mail, Query};
use crate::models::{AccountConfig, ServerSearchCursor, now_ms, roles};
use crate::rules::Sorter;
use crate::search::Expr;
use crate::search::server::{self, Folders, GraphSearch, Listed};
use crate::sync::engine::{SERVER_SEARCH_PAGES, ServerHits, SyncCtx, note_limit};
use crate::sync::ingest::{self, Importer};
use crate::waiting::large_step;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// The most messages one `$search` gives, whatever their pages.
const MOST_FOUND: u64 = 1000;

/// How long after somebody asked a search goes on to further pages. It then
/// keeps what it found and tells where it goes on from, before the app stops
/// waiting for it.
pub(super) const SEARCH_TIME: Duration = Duration::from_secs(90);

/// What a worker's searches keep from one to the next.
pub(super) struct Found {
    /// The receipt time from which new mail notifies (see [`deliver`]).
    live_since: i64,
    /// The folders known not to be among those the user sees.
    elsewhere: HashSet<String>,
}

impl Found {
    pub(super) fn new(live_since: i64) -> Self {
        Self {
            live_since,
            elsewhere: HashSet::new(),
        }
    }
}

/// A search somebody asked for.
pub(super) struct Request {
    pub(super) tree: Expr,
    pub(super) cursor: Box<ServerSearchCursor>,
    pub(super) limit: usize,
    /// When it stops going on to further pages.
    pub(super) until: Instant,
    pub(super) complete: oneshot::Sender<std::result::Result<ServerHits, String>>,
}

/// Does the account's searches, one after another.
pub(super) async fn run(ctx: SyncCtx, config: AccountConfig, mut asked: mpsc::Receiver<Request>) {
    let mut client = None;
    let mut found = Found::new(ingest::live_since(now_ms()));
    while let Some(request) = asked.recv().await {
        let Request {
            tree,
            cursor,
            limit,
            until,
            complete,
        } = request;
        let goes_on = || !complete.is_closed();
        if !goes_on() {
            continue;
        }
        let result = match ctx.pace.account(config.id).paused() {
            // The server asked to wait.
            Some(pause) => Err(pause.reason),
            None => large_step(async {
                let client = body_client(&ctx, &config, &mut client).await?;
                search_server(
                    &ctx, &config, client, &tree, &cursor, limit, until, &mut found, &goes_on,
                )
                .await
            })
            .await
            .map_err(|error| {
                note_limit(&ctx, config.id, &error);
                client = None;
                error.to_string()
            }),
        };
        let _ = complete.send(result);
    }
}

/// A folder of the account.
struct Known {
    id: i64,
    role: Option<String>,
}

/// The account's folders by the server's ids of them.
type Places = HashMap<String, Known>;

async fn places(ctx: &SyncCtx, account_id: i64) -> Result<Places> {
    let folders = ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id))
        .await?;
    Ok(folders
        .into_iter()
        .map(|folder| {
            let known = Known {
                id: folder.id,
                role: folder.role,
            };
            (folder.ews_id, known)
        })
        .collect())
}

/// Whether `item` can be what `tree` looks for. Trash and Spam stay out of a
/// search that names no folder, as mail lists leave them out. A message on its
/// way out stays out until the server filed it in Sent Items, as in the sync.
pub(super) fn wanted(tree: &Expr, item: &Item, role: Option<&str>) -> bool {
    if item.submitted() {
        return false;
    }
    if !tree.names_folder() && matches!(role, Some(roles::TRASH | roles::SPAM)) {
        return false;
    }
    let listed = Listed {
        role,
        unread: !item.is_read,
        starred: item.flagged(),
        has_attachments: item.has_attachments,
        received_ms: item.received_ms.or(item.sent_ms),
        message_id: item.message_id.as_deref(),
    };
    server::may_match(tree, &listed)
}

/// Searches the account's mail in Microsoft Graph for `tree` from `cursor`:
/// the newest `limit` messages it finds that aren't kept here, which are kept
/// as their headers, and the ones kept here already that it passes. Bodies
/// come when opened. It passes over what is in the folders that `cursor` leaves
/// out. It ends before its next page, with nothing, once nobody waits for it,
/// which `goes_on` tells, and with what it has at `until`, or when the server
/// asks the account to wait.
#[allow(clippy::too_many_arguments)]
pub(super) async fn search_server(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    tree: &Expr,
    cursor: &ServerSearchCursor,
    limit: usize,
    until: Instant,
    found: &mut Found,
    goes_on: &(dyn Fn() -> bool + Sync),
) -> Result<ServerHits> {
    // The app doesn't ask it of an Exchange server (see
    // `Core::search_server`).
    let Mailbox::Graph(graph) = client else {
        return Err(CoreError::Other(
            "Flectar Mail doesn't search Exchange servers yet".into(),
        ));
    };
    let Found {
        live_since,
        elsewhere,
    } = found;
    let account_id = config.id;
    let nothing = ServerHits {
        message_ids: Vec::new(),
        next: None,
    };
    let request = server::graph(tree);
    if request == GraphSearch::Nothing {
        return Ok(nothing);
    }
    let mut places = places(ctx, account_id).await?;
    // Before the account's first sync there are no folders to place mail in.
    let mut refreshed = places.is_empty();
    if refreshed {
        places = read_folders(ctx, account_id, graph).await?;
    }
    let left_out = |known: &Known| cursor.left_out.contains(&known.id);
    let folder = match server::search_folders(tree) {
        Folders::Roles(named) => {
            // A message is in one folder.
            let role = named[0];
            let placed = places
                .iter()
                .find(|(_, known)| known.role.as_deref() == Some(role) && !left_out(known));
            match placed {
                Some((id, _)) if named.iter().all(|other| *other == role) => Some(id.clone()),
                _ => return Ok(nothing),
            }
        }
        Folders::All | Folders::Usual => None,
    };

    // Graph's results a page at a time, until enough of them aren't kept
    // here or they end.
    let mut at = cursor.clone();
    let mut ids = Vec::new();
    let mut met = HashSet::new();
    let mut missing = Vec::new();
    let mut more = true;
    for turn in 0..SERVER_SEARCH_PAGES {
        if !goes_on() {
            return Ok(nothing);
        }
        if let Some(pause) = ctx.pace.account(account_id).paused() {
            if ids.is_empty() {
                return Err(CoreError::Other(pause.reason));
            }
            break;
        }
        // Each search gets a page further, however slow the server is.
        if turn > 0 && Instant::now() >= until {
            break;
        }
        let link = at.page_token.as_deref().filter(|link| !link.is_empty());
        let page = match &request {
            GraphSearch::Search(query) => {
                let within = at
                    .sent_until
                    .as_deref()
                    .map(|day| server::sent_until(query, day));
                let query = Query::Search(within.as_deref().unwrap_or(query));
                graph.search(folder.as_deref(), query, limit, link).await?
            }
            GraphSearch::Filter(filter) => {
                let query = Query::Filter(filter);
                graph.search(folder.as_deref(), query, limit, link).await?
            }
            GraphSearch::Nothing => return Ok(nothing),
        };
        // A folder made since the last sync has mail to show too.
        let unplaced = |places: &Places, elsewhere: &HashSet<String>| {
            page.items
                .iter()
                .filter_map(|item| item.folder_id.clone())
                .filter(|id| !places.contains_key(id) && !elsewhere.contains(id))
                .collect::<Vec<_>>()
        };
        if !unplaced(&places, elsewhere).is_empty() {
            if !refreshed {
                refreshed = true;
                places = read_folders(ctx, account_id, graph).await?;
            }
            // What is in none of the folders the user sees isn't mail.
            elsewhere.extend(unplaced(&places, elsewhere));
        }

        let read = page.items.len() as u64;
        let oldest = page
            .items
            .iter()
            .filter_map(|item| item.sent_ms.or(item.received_ms))
            .min();
        let matching = page
            .items
            .into_iter()
            .filter(|item| {
                item.folder_id
                    .as_ref()
                    .and_then(|id| places.get(id))
                    .is_some_and(|known| {
                        !left_out(known) && wanted(tree, item, known.role.as_deref())
                    })
            })
            .collect::<Vec<_>>();
        let matching_ids = matching
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let kept = ctx
            .db
            .read(move |conn| repo::ews::known_ids(conn, account_id, &matching_ids))
            .await?;
        let mut full = false;
        for item in matching {
            if met.contains(&item.id) {
                continue;
            }
            let new = !kept.contains(&item.id);
            // The rest of the page comes next, when what this one takes of
            // it is kept here.
            if new && missing.len() >= limit {
                full = true;
                break;
            }
            met.insert(item.id.clone());
            ids.push(item.id.clone());
            if new {
                missing.push(item);
            }
        }
        if full {
            break;
        }

        at.position += read;
        at.oldest_sent = [at.oldest_sent, oldest].into_iter().flatten().min();
        at.page_token = page.next;
        if at.page_token.is_none() {
            // One `$search` gives the newest messages it finds and stops, so
            // the mail before those is searched next, until that has nothing
            // older.
            let day = match &request {
                GraphSearch::Search(_) => at.oldest_sent.and_then(server::last_day_sent),
                _ => None,
            };
            if day.is_none() {
                more = false;
                break;
            }
            let stuck = day == at.sent_until;
            if stuck {
                if at.position < MOST_FOUND {
                    more = false;
                    break;
                }
                // What this page found shows first.
                if missing.is_empty() {
                    return Err(CoreError::Exchange(
                        "Microsoft found too many messages sent within two days to list them all. Add more words to the search.".into(),
                    ));
                }
            }
            at = ServerSearchCursor {
                sent_until: day,
                ..ServerSearchCursor::default()
            };
            if stuck {
                break;
            }
        }
        if missing.len() >= limit {
            break;
        }
    }

    if !missing.is_empty() {
        let stored = store_found(ctx, account_id, *live_since, missing).await?;
        publish(ctx, stored.thread_ids, Vec::new()).await;
        let done = delivered(
            ctx,
            config,
            client,
            stored.proves,
            stored.notified,
            stored.waiting,
        )
        .await;
        // Rules may have filed new mail, which the server has to do too.
        ctx.run_actions(account_id).await;
        done?;
    }
    let message_ids = ctx
        .db
        .read(move |conn| {
            let mut message_ids = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(kept) = repo::ews::message(conn, account_id, id)? {
                    message_ids.push(kept.id);
                }
            }
            Ok(message_ids)
        })
        .await?;
    Ok(ServerHits {
        message_ids,
        next: more.then_some(at),
    })
}

/// Brings the account's folders up to date with the server's, as a sync pass
/// starts by doing.
async fn read_folders(ctx: &SyncCtx, account_id: i64, graph: &Mail) -> Result<Places> {
    let known = graph_known(graph).await?;
    graph_folders(ctx, account_id, graph, &known).await?;
    places(ctx, account_id).await
}

/// The mail a search stored.
struct Kept {
    /// The threads it's in.
    thread_ids: Vec<i64>,
    /// Those of them with new mail to tell of.
    notified: Vec<i64>,
    /// New mail whose rules wait for its body.
    waiting: Vec<i64>,
    /// Some of it is in Sent or the Inbox, so it can prove that a message
    /// went out.
    proves: bool,
}

/// Keeps the messages found, as their headers. History notifies of nothing,
/// and rules leave it as it is. New mail the sync hasn't come to yet is
/// delivered here, as the sync only delivers mail that isn't here.
async fn store_found(
    ctx: &SyncCtx,
    account_id: i64,
    live_since: i64,
    found: Vec<Item>,
) -> Result<Kept> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // The folders as they are now.
            let folders = repo::ews::synced_folders(&tx, account_id)?
                .into_iter()
                .map(|folder| (folder.ews_id.clone(), folder))
                .collect::<HashMap<_, _>>();
            let mut importer = Importer::new(&tx, account_id)?;
            let sorter = Sorter::load(&tx, account_id)?;
            let mut adopted = Vec::new();
            let mut waiting = Vec::new();
            let mut proves = false;
            // How far up each folder's running listing began.
            let mut named = HashMap::new();
            for item in &found {
                let Some(folder) = item.folder_id.as_ref().and_then(|id| folders.get(id)) else {
                    continue;
                };
                // A sync may have brought it meanwhile.
                if repo::ews::message(&tx, account_id, &item.id)?.is_some() {
                    continue;
                }
                let role = folder.role.as_deref();
                proves |= matches!(role, Some(roles::SENT | roles::INBOX));
                let mut new = folder.awaits(item.received_ms, live_since);
                // A listing starts with the newest message. What is newer
                // than all it named came in later, also before this worker
                // started. Before its first page it has named nothing.
                if !new && folder.listing && folder.item_state.is_some() {
                    let newest = match named.get(&folder.id) {
                        Some(newest) => *newest,
                        None => {
                            let newest = repo::ews::newest_named(&tx, folder.id)?;
                            named.insert(folder.id, newest);
                            newest
                        }
                    };
                    new = item
                        .received_ms
                        .zip(newest)
                        .is_some_and(|(received, newest)| received > newest);
                }
                let place = Place {
                    folder_id: folder.id,
                    role,
                    unlisted: new || folder.listing,
                };
                match store_new(&tx, &mut importer, account_id, &item.id, item, place)? {
                    Stored::New(headers, imported) if new => {
                        if deliver(
                            &tx,
                            &mut importer,
                            &sorter,
                            live_since,
                            item,
                            &headers,
                            &imported,
                        )? {
                            waiting.push(imported.message_id);
                        }
                    }
                    Stored::New(headers, imported) => {
                        keep_history(&tx, &importer, &headers, &imported)?;
                    }
                    Stored::SentHere(Some(thread_id)) => {
                        repo::threads::recompute(&tx, thread_id)?;
                        adopted.push(thread_id);
                    }
                    Stored::SentHere(None) | Stored::Leaving | Stored::Unwanted => {}
                }
            }
            let (mut thread_ids, notified) = importer.finish(&tx)?;
            for thread_id in adopted {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            tx.commit()?;
            Ok(Kept {
                thread_ids,
                notified,
                waiting,
                proves,
            })
        })
        .await
}
