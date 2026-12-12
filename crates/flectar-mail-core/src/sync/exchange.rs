//! Exchange accounts: mail sync over Exchange Web Services.
//!
//! One session signs in to the account's EWS endpoint (NTLM, then the
//! server's session cookie), lists the folder hierarchy, and syncs each mail
//! folder's items incrementally. New messages are stored through the shared
//! importer, and the server's sync state is kept so the next sync only asks
//! for changes.

use super::engine::{
    PriorityFetchCmd, RestoreRequest, ServerHits, SyncCmd, SyncCtx, caught_up, check_interval,
    set_state, set_state_error, wait_for_turn,
};
use super::ingest::{self, Delivery, Importer};
use super::pacing::{self, Backoff};
use crate::accounts::credentials::{self, Slot};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::exchange::client::{EwsClient, ews_url};
use crate::models::{AccountConfig, AccountSettings, now_ms, roles};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ews::find_item::{FieldOrder, FindItem, QueryString, SortDirection, SortOrder, Traversal};
use ews::get_item::GetItem;
use ews::sync_folder_hierarchy::Change as FolderChange;
use ews::sync_folder_hierarchy::SyncFolderHierarchy;
use ews::sync_folder_items::Change as ItemChange;
use ews::sync_folder_items::SyncFolderItems;
use ews::{
    BaseFolderId, BaseItemId, BasePoint, BaseShape, Folder, FolderShape, ItemShape,
    OperationResponse, PathToElement, RealItem, ResponseClass, View,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

/// The most item changes one sync handles before it leaves the rest for the
/// next check.
const CHANGES_PER_SYNC: usize = 400;
/// The most item changes one SyncFolderItems request asks for.
const CHANGES_PER_REQUEST: u16 = 100;
/// The most messages one folder sync fetches in one session.
const MESSAGES_PER_SYNC: usize = 100;

/// Everything an Exchange account worker listens to.
pub(crate) struct Inputs {
    pub commands: mpsc::Receiver<SyncCmd>,
    pub reads: mpsc::Receiver<PriorityFetchCmd>,
    pub restores: mpsc::Receiver<RestoreRequest>,
    pub settings: watch::Receiver<AccountSettings>,
}

pub(crate) async fn run(ctx: SyncCtx, mut config: AccountConfig, mut inputs: Inputs) {
    let account_id = config.id;
    let mut waiters: Vec<oneshot::Sender<std::result::Result<(), String>>> = Vec::new();
    let mut next_sync = Some(Instant::now());
    let mut backoff = Backoff::default();
    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, account_id, &mut inputs.commands, &mut waiters).await {
        return;
    }
    loop {
        if next_sync.is_some_and(|at| at <= Instant::now()) {
            let started = now_ms();
            // The next check as the account's settings say, varied a little
            // so accounts don't check together.
            let interval = check_interval(&ctx.db, &config.settings).await;
            next_sync = match sync(&ctx, &config).await {
                Ok(()) => {
                    backoff.reset();
                    set_state(&ctx, account_id, "idle").await;
                    caught_up(&ctx, account_id, started).await;
                    finish(&mut waiters, Ok(()));
                    interval.map(|interval| Instant::now() + pacing::varied(interval))
                }
                Err(error) => {
                    tracing::warn!(account_id, %error, "EWS sync failed");
                    let message = error.to_string();
                    set_state_error(&ctx, account_id, "offline", &message).await;
                    finish(&mut waiters, Err(message));
                    Some(Instant::now() + backoff.after(&error).duration)
                }
            };
        }
        let wake = async {
            match next_sync {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            command = inputs.commands.recv() => match command {
                None | Some(SyncCmd::Shutdown) => return,
                Some(SyncCmd::SyncNow { complete }) => {
                    waiters.extend(complete);
                    next_sync = Some(Instant::now());
                }
                // The mail's bodies are stored with each message.
                Some(SyncCmd::FetchBody { .. }) => {}
                Some(SyncCmd::RunActions) => {
                    if let Err(error) = run_actions(&ctx, &config).await {
                        tracing::warn!(account_id, %error, "Exchange actions failed");
                    }
                }
            },
            read = inputs.reads.recv() => match read {
                None => return,
                Some(PriorityFetchCmd::Body(_)) => {}
                Some(PriorityFetchCmd::Attachment { complete, .. }) => {
                    let _ = complete.send(Err(
                        "attachments of Exchange mail are read from the stored message".into(),
                    ));
                }
                Some(PriorityFetchCmd::Search {
                    tree,
                    cursor,
                    limit,
                    complete,
                }) => {
                    let result = search_server(&ctx, &config, &tree, &cursor, limit)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = complete.send(result);
                }
            },
            request = inputs.restores.recv() => match request {
                None => return,
                Some(request) => {
                    let result = restore(&ctx, &config, request.message_id)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = request.complete.send(result);
                }
            },
            changed = inputs.settings.changed() => {
                if changed.is_err() {
                    return;
                }
                config.settings = inputs.settings.borrow_and_update().clone();
                next_sync = Some(Instant::now());
            },
            () = wake => {}
        }
    }
}

fn finish(
    waiters: &mut Vec<oneshot::Sender<std::result::Result<(), String>>>,
    result: std::result::Result<(), String>,
) {
    for waiter in waiters.drain(..) {
        let _ = waiter.send(result.clone());
    }
}

/// Signs in and runs the account's due actions.
async fn run_actions(ctx: &SyncCtx, config: &AccountConfig) -> Result<()> {
    let password =
        credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password).await?;
    let client =
        EwsClient::connect(&ews_url(&config.incoming_host), &config.username, &password).await?;
    crate::exchange::actions::run_due_actions(ctx, config, &client).await
}

/// One sync of the account: sign in, folder hierarchy, then folders' mail.
async fn sync(ctx: &SyncCtx, config: &AccountConfig) -> Result<()> {
    let password =
        credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password).await?;
    let client =
        EwsClient::connect(&ews_url(&config.incoming_host), &config.username, &password).await?;
    // Queued actions first, so their server-side changes are what the pull
    // below sees.
    if let Err(error) = crate::exchange::actions::run_due_actions(ctx, config, &client).await {
        tracing::warn!(account_id = config.id, %error, "Exchange actions failed");
    }
    sync_folder_hierarchy(ctx, config, &client).await?;
    let folders = ctx
        .db
        .read({
            let account_id = config.id;
            move |conn| repo::folders::list(conn, Some(account_id))
        })
        .await?;
    for folder in folders {
        if !folder.selectable {
            continue;
        }
        if let Err(error) = sync_folder_items(ctx, config, &client, &folder).await {
            tracing::warn!(folder = %folder.path, %error, "syncing an Exchange folder failed");
        }
    }
    Ok(())
}

/// Lists folders created, updated or deleted on the server since the last
/// sync and keeps the local folder list in step.
async fn sync_folder_hierarchy(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &EwsClient,
) -> Result<()> {
    let account_id = config.id;
    let mut state: Option<String> = ctx
        .db
        .read(move |conn| repo::ews::hierarchy_state(conn, account_id))
        .await?;
    // Without a state the server lists every folder again, and folders it no
    // longer has (or that hold no mail) can be let go of.
    let full_sync = state.is_none();
    let mut changes = Vec::new();
    loop {
        let message = client
            .call(SyncFolderHierarchy {
                folder_shape: FolderShape {
                    base_shape: BaseShape::Default,
                    // The default shape leaves the parent out, and the local
                    // folder tree is built from it. The class tells mail
                    // folders from the calendar, contacts and the rest.
                    additional_properties: Some(vec![
                        PathToElement::FieldURI {
                            field_URI: "folder:ParentFolderId".to_string(),
                        },
                        PathToElement::FieldURI {
                            field_URI: "folder:FolderClass".to_string(),
                        },
                    ]),
                },
                sync_folder_id: Some(BaseFolderId::DistinguishedFolderId {
                    id: "msgfolderroot".to_string(),
                    change_key: None,
                    mailbox: None,
                }),
                sync_state: state.clone(),
            })
            .await?;
        for change in message.changes.inner {
            changes.push(change);
        }
        state = Some(message.sync_state);
        if message.includes_last_folder_in_range {
            break;
        }
    }
    let state = state;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut pending = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for change in changes {
                match change {
                    FolderChange::Create { folder } | FolderChange::Update { folder } => {
                        if let Some(entry) = folder_entry(&folder) {
                            seen.insert(entry.ews_id.clone());
                            pending.push(entry);
                        }
                    }
                    FolderChange::Delete { folder_id } => {
                        repo::ews::drop_folder(&tx, account_id, &folder_id.id)?;
                    }
                }
            }
            // Let go of the folders the server no longer lists (or that hold
            // no mail) before placing the rest, so children of a dropped
            // folder are left out with it instead of outliving it.
            if full_sync {
                for (ews_id, _) in repo::ews::list(&tx, account_id)? {
                    if !seen.contains(&ews_id) {
                        repo::ews::drop_folder(&tx, account_id, &ews_id)?;
                    }
                }
                while repo::ews::drop_folders_under_missing(&tx, account_id)? > 0 {}
            }
            upsert_folders(&tx, account_id, pending)?;
            if let Some(state) = state {
                repo::ews::set_hierarchy_state(&tx, account_id, &state)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
}

/// One EWS folder to place: its EWS id, shown name and EWS parent.
struct FolderEntry {
    ews_id: String,
    name: String,
    parent: Option<String>,
}

/// The entry of a folder that holds mail. Calendar, contacts, tasks and the
/// other non-mail folders stay out.
fn folder_entry(folder: &Folder) -> Option<FolderEntry> {
    let Folder::Folder {
        folder_id,
        display_name,
        parent_folder_id,
        folder_class,
        ..
    } = folder
    else {
        return None;
    };
    let name = display_name.as_deref()?.trim();
    if name.is_empty() {
        return None;
    }
    if folder_class.as_deref().is_some_and(holds_no_mail) {
        return None;
    }
    Some(FolderEntry {
        ews_id: folder_id.as_ref()?.id.clone(),
        name: name.to_owned(),
        parent: parent_folder_id.as_ref().map(|parent| parent.id.clone()),
    })
}

/// Whether a folder class says the folder holds something other than mail.
/// Exchange keeps its mail in `IPF.Note` folders, and everything else beside
/// them: `IPF` alone is the Yammer container, `IPF.StickyNote` the notes,
/// `IPF.Journal`, `IPF.Configuration`, `IPF.Files` and so on. The conversation
/// containers carry an `IPF.Note` subclass but hold no mail either.
fn holds_no_mail(class: &str) -> bool {
    !class.starts_with("IPF.Note") || class.starts_with("IPF.Note.Microsoft.Conversation")
}

/// Adds or updates the local folders, parents before their children, so each
/// path follows the Exchange tree.
fn upsert_folders(
    conn: &rusqlite::Connection,
    account_id: i64,
    mut pending: Vec<FolderEntry>,
) -> Result<()> {
    // A folder whose parent is neither here nor placed yet waits a round;
    // a cycle in the server's tree would otherwise loop forever.
    while !pending.is_empty() {
        let mut next = Vec::new();
        let mut placed = Vec::new();
        for entry in pending {
            let parent = match &entry.parent {
                None => Some(None),
                Some(parent) => {
                    if let Some(parent) = placed
                        .iter()
                        .find(|(ews_id, _)| ews_id == parent)
                        .map(|(_, folder)| *folder)
                    {
                        Some(Some(parent))
                    } else {
                        repo::ews::folder_local_id(conn, account_id, parent)?.map(Some)
                    }
                }
            };
            let Some(parent) = parent else {
                next.push(entry);
                continue;
            };
            let path = match parent {
                Some(parent_id) => {
                    let parent = repo::folders::get(conn, parent_id)?
                        .ok_or_else(|| CoreError::NotFound(format!("folder {parent_id}")))?;
                    format!("{}/{name}", parent.path, name = entry.name)
                }
                None => entry.name.clone(),
            };
            let folder = match repo::ews::folder_local_id(conn, account_id, &entry.ews_id)? {
                // The folder is known: follow the server's tree by renaming it
                // where it stands, so its messages and settings come along.
                Some(folder) => {
                    let current = repo::folders::get(conn, folder)?
                        .ok_or_else(|| CoreError::NotFound(format!("folder {folder}")))?;
                    if current.path != path {
                        if repo::folders::path_exists(conn, account_id, &path)? {
                            tracing::warn!(
                                account_id,
                                ews_id = %entry.ews_id,
                                path,
                                "an Exchange folder's new path is taken; keeping its old one"
                            );
                        } else {
                            repo::folders::rename_tree(
                                conn,
                                account_id,
                                &current.path,
                                &path,
                                "/",
                            )?;
                        }
                    }
                    folder
                }
                None => {
                    // Roles belong to the top-level well-known folders only.
                    let role = match parent {
                        None => role_for_name(&entry.name),
                        Some(_) => None,
                    };
                    repo::folders::upsert_discovered(
                        conn,
                        account_id,
                        &path,
                        Some("/"),
                        role,
                        true,
                        repo::folders::FolderPermissions::FULL,
                    )?
                }
            };
            repo::folders::set_parent(conn, folder, parent)?;
            repo::ews::set_folder(conn, account_id, &entry.ews_id, folder)?;
            placed.push((entry.ews_id, folder));
        }
        if placed.is_empty() {
            tracing::warn!(
                account_id,
                folders = next.len(),
                "Exchange folders whose parents are unknown were left out"
            );
            break;
        }
        pending = next;
    }
    Ok(())
}

/// The role a well-known Exchange folder name stands for.
fn role_for_name(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "inbox" => Some(roles::INBOX),
        "sent items" | "sent" => Some(roles::SENT),
        "drafts" => Some(roles::DRAFTS),
        "deleted items" | "trash" => Some(roles::TRASH),
        "junk email" | "junk e-mail" | "spam" => Some(roles::SPAM),
        "archive" | "archive mailbox" => Some(roles::ARCHIVE),
        _ => None,
    }
}

/// Syncs one folder's items: creates are fetched and stored, flag changes
/// applied, and deletions removed.
async fn sync_folder_items(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &EwsClient,
    folder: &repo::folders::Folder,
) -> Result<()> {
    let account_id = config.id;
    let Some(ews_id) = ctx
        .db
        .read({
            let folder_id = folder.id;
            move |conn| repo::ews::folder_id(conn, account_id, folder_id)
        })
        .await?
    else {
        return Ok(());
    };
    let mut state: Option<String> = ctx
        .db
        .read({
            let folder_id = folder.id;
            move |conn| repo::ews::folder_state(conn, account_id, folder_id)
        })
        .await?;
    let mut handled = 0;
    let mut stored = 0;
    loop {
        let message = client
            .call(SyncFolderItems {
                item_shape: ItemShape {
                    base_shape: BaseShape::IdOnly,
                    include_mime_content: Some(false),
                    additional_properties: None,
                },
                sync_folder_id: BaseFolderId::FolderId {
                    id: ews_id.clone(),
                    change_key: None,
                },
                sync_state: state.clone(),
                ignore: None,
                max_changes_returned: CHANGES_PER_REQUEST,
                sync_scope: None,
            })
            .await?;
        let mut pending: Vec<RealItem> = Vec::new();
        for change in message.changes.inner {
            handled += 1;
            match change {
                ItemChange::Create { item } => pending.push(item),
                ItemChange::Update { item } => pending.push(item),
                ItemChange::ReadFlagChange { item_id, is_read } => {
                    let item_id = item_id.id;
                    ctx.db
                        .write({
                            let folder_id = folder.id;
                            move |conn| {
                                repo::ews::set_item_read(
                                    conn, account_id, folder_id, &item_id, is_read,
                                )
                            }
                        })
                        .await?;
                }
                ItemChange::Delete { item_id } => {
                    let item_id = item_id.id;
                    ctx.db
                        .write({
                            let folder_id = folder.id;
                            move |conn| {
                                repo::ews::delete_item(conn, account_id, folder_id, &item_id)
                            }
                        })
                        .await?;
                }
            }
        }
        let mut incomplete = false;
        for item in pending {
            if stored >= MESSAGES_PER_SYNC {
                // The rest of this batch is fetched on the next sync, from
                // the state before it.
                incomplete = true;
                break;
            }
            let RealItem::Message(message) = item else {
                // Calendar items and the like are not mail.
                continue;
            };
            let Some(item_id) = message.item_id else {
                continue;
            };
            if fetch_message(
                ctx,
                config,
                client,
                folder,
                &item_id.id,
                item_id.change_key.as_deref(),
                false,
            )
            .await?
            {
                stored += 1;
            }
        }
        let last = message.includes_last_item_in_range;
        if incomplete {
            break;
        }
        let next = message.sync_state;
        let folder_id = folder.id;
        let saved = next.clone();
        ctx.db
            .write(move |conn| repo::ews::set_folder_state(conn, account_id, folder_id, &saved))
            .await?;
        state = Some(next);
        if last || handled >= CHANGES_PER_SYNC {
            break;
        }
    }
    Ok(())
}

/// Fetches one message's MIME content and stores it. Returns whether it was
/// stored as a new message. `quiet` keeps found mail from running rules or
/// announcing itself as new.
#[allow(clippy::too_many_arguments)]
async fn fetch_message(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &EwsClient,
    folder: &repo::folders::Folder,
    item_id: &str,
    change_key: Option<&str>,
    quiet: bool,
) -> Result<bool> {
    let response = client
        .call_raw(GetItem {
            item_shape: ItemShape {
                base_shape: BaseShape::IdOnly,
                include_mime_content: Some(true),
                additional_properties: None,
            },
            item_ids: vec![BaseItemId::ItemId {
                id: item_id.to_owned(),
                change_key: None,
            }],
        })
        .await?;
    let mut messages = response.into_response_messages();
    let Some(ResponseClass::Success(message)) = messages.pop() else {
        return Ok(false);
    };
    for item in message.items.inner {
        let RealItem::Message(message) = item else {
            continue;
        };
        let Some(mime) = message.mime_content else {
            continue;
        };
        let raw = BASE64_STANDARD
            .decode(mime.content.trim())
            .map_err(|error| CoreError::Ews(format!("message content: {error}")))?;
        let received_ms = message
            .date_time_received
            .map(|time| time.0.unix_timestamp() * 1000);
        let seen = message.is_read.unwrap_or(false);
        let draft = message.is_draft.unwrap_or(false);
        let has_attachments = message.has_attachments.unwrap_or(false);
        let size = message.size.and_then(|size| i64::try_from(size).ok());
        return store(
            ctx,
            config,
            folder,
            item_id,
            change_key,
            raw,
            DeliveryFields {
                received_ms,
                seen,
                draft,
                has_attachments,
                size,
            },
            quiet,
        )
        .await;
    }
    Ok(false)
}

/// What the server said about a message besides its content.
struct DeliveryFields {
    received_ms: Option<i64>,
    seen: bool,
    draft: bool,
    has_attachments: bool,
    size: Option<i64>,
}

/// Keep a fetched message: its original on stable storage first, then one
/// durable transaction that makes it part of the account.
#[allow(clippy::too_many_arguments)]
async fn store(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder: &repo::folders::Folder,
    item_id: &str,
    change_key: Option<&str>,
    raw: Vec<u8>,
    fields: DeliveryFields,
    quiet: bool,
) -> Result<bool> {
    let account_id = config.id;
    let (parsed, raw) = tokio::task::spawn_blocking(move || (ingest::parse_or_text(&raw), raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?;
    let path = new_original_path(ctx, account_id);
    crate::file_io::write_durable(&path, &raw, "Exchange message").await?;
    let header_fields = crate::mime::header_fields(&raw);
    drop(raw);
    let calendar_events = ingest::calendar_parts(&parsed);
    let path_string = path.to_string_lossy().into_owned();
    let folder_id = folder.id;
    let folder_role = folder.role.clone();
    let item_id = item_id.to_owned();
    let change_key = change_key.map(str::to_owned);
    let committed = ctx
        .db
        .write_durable(move |tx| {
            // A message the account already has stays where it is.
            if let Some(message_id) = parsed.headers.message_id.as_deref()
                && let Some(existing) = repo::messages::by_message_id(tx, account_id, message_id)?
            {
                repo::ews::record_item(
                    tx,
                    account_id,
                    folder_id,
                    &item_id,
                    change_key.as_deref(),
                    Some(existing.id),
                )?;
                return Ok(None);
            }
            let mut importer = Importer::new(tx, account_id)?;
            let imported = importer.insert(
                tx,
                &parsed.headers,
                &Delivery {
                    folder_id,
                    folder_role: folder_role.as_deref(),
                    uid: None,
                    received_ms: fields.received_ms,
                    seen: fields.seen,
                    flagged: false,
                    draft: fields.draft,
                    has_attachments: fields.has_attachments,
                    size: fields.size,
                    // The device records the answer.
                    receipt_handled: false,
                },
            )?;
            let receipt_threads =
                ingest::store_body(tx, imported.message_id, &path_string, &parsed)?;
            repo::threads::recompute(tx, imported.thread_id)?;
            if !crate::turn_away(tx, imported.message_id)? {
                if quiet {
                    // Found mail is old mail: it does not run rules or
                    // announce itself.
                    importer.announce(tx, &imported, false)?;
                } else {
                    let sorted = crate::rules::Sorter::load(tx, account_id)?.arrived(
                        tx,
                        imported.message_id,
                        crate::rules::Arrival {
                            headers: Some(header_fields),
                            text: parsed.text.clone(),
                            attachments_known: true,
                        },
                    )?;
                    if !sorted.unwanted {
                        importer.learn_contacts(tx, &parsed.headers, &imported)?;
                    }
                    importer.announce(tx, &imported, !sorted.silent())?;
                }
            }
            let message_id = imported.message_id;
            let (mut thread_ids, fresh) = importer.finish(tx)?;
            for thread_id in receipt_threads {
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            repo::ews::record_item(
                tx,
                account_id,
                folder_id,
                &item_id,
                change_key.as_deref(),
                Some(message_id),
            )?;
            Ok(Some((message_id, thread_ids, fresh)))
        })
        .await;
    let (message_id, thread_ids, fresh) = match committed {
        Ok(Some(inserted)) => inserted,
        Ok(None) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Ok(false);
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
    };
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
    ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    if !quiet && !fresh.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh,
        });
    }
    Ok(true)
}

/// Download a stored message's original again after its file went missing
/// from this device. Returns the new file's path.
async fn restore(ctx: &SyncCtx, config: &AccountConfig, message_id: i64) -> Result<String> {
    let account_id = config.id;
    let password =
        credentials::load_async(ctx.credentials.clone(), account_id, Slot::Password).await?;
    let client =
        EwsClient::connect(&ews_url(&config.incoming_host), &config.username, &password).await?;
    let item_id = ctx
        .db
        .read(move |conn| repo::ews::item_for_message(conn, message_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("the message on the server".into()))?;
    let raw = crate::exchange::messages::mime_content(&client, &item_id)
        .await?
        .ok_or_else(|| CoreError::NotFound("the message on the server".into()))?;
    let path = new_original_path(ctx, account_id);
    crate::file_io::write_durable(&path, &raw, "Exchange message").await?;
    let path_string = path.to_string_lossy().into_owned();
    let new_path = path_string.clone();
    let replaced = ctx
        .db
        .write_durable(move |tx| {
            let previous = repo::messages::get_row(tx, message_id)?
                .ok_or_else(|| CoreError::NotFound("message".into()))?
                .raw_path;
            tx.execute(
                "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                rusqlite::params![message_id, new_path],
            )?;
            Ok(previous)
        })
        .await;
    match replaced {
        Ok(Some(previous)) if previous != path_string => {
            let _ = tokio::fs::remove_file(previous).await;
        }
        Ok(_) => {}
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
    }
    Ok(path_string)
}

/// Searches the account's Exchange folders for `tree`, one indexed page of
/// each folder at a time: the newest matches not kept here are fetched and
/// kept, and the matches already kept are returned. Their bodies come when
/// opened.
async fn search_server(
    ctx: &SyncCtx,
    config: &AccountConfig,
    tree: &crate::search::Expr,
    cursor: &crate::models::ServerSearchCursor,
    limit: usize,
) -> Result<ServerHits> {
    use crate::search::server::{Folders, server_folders};
    let query = crate::search::server::ews(tree, &chrono::Local);
    let scope = server_folders(tree);
    let account_id = config.id;
    let folders = ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await?
        .into_iter()
        .filter(|folder| folder.selectable)
        .filter(|folder| match &scope {
            Folders::Roles(roles) => folder
                .role
                .as_deref()
                .is_some_and(|role| roles.contains(&role)),
            Folders::All => true,
            Folders::Usual => !matches!(folder.role.as_deref(), Some("trash" | "spam")),
        })
        .collect::<Vec<_>>();
    let password =
        credentials::load_async(ctx.credentials.clone(), account_id, Slot::Password).await?;
    let client =
        EwsClient::connect(&ews_url(&config.incoming_host), &config.username, &password).await?;
    let mut message_ids = Vec::new();
    let mut next_below: Vec<(i64, u32)> = Vec::new();
    let mut more = false;
    let mut stored = 0usize;
    for folder in &folders {
        let folder_id = folder.id;
        let ews_id = ctx
            .db
            .read(move |conn| repo::ews::folder_id(conn, account_id, folder_id))
            .await?;
        let Some(ews_id) = ews_id else {
            continue;
        };
        let offset = cursor
            .below
            .iter()
            .find(|(id, _)| *id == folder.id)
            .map(|(_, offset)| *offset)
            .unwrap_or(0);
        let wanted = limit.saturating_sub(stored).max(1);
        let response = client
            .call(FindItem {
                traversal: Traversal::Shallow,
                item_shape: ItemShape {
                    base_shape: BaseShape::IdOnly,
                    include_mime_content: Some(false),
                    additional_properties: None,
                },
                view: Some(View::IndexedPageItemView {
                    max_entries_returned: Some(wanted),
                    offset: usize::try_from(offset).unwrap_or(usize::MAX),
                    base_point: BasePoint::Beginning,
                }),
                sort_order: Some(SortOrder {
                    field_order: FieldOrder {
                        order: SortDirection::Descending,
                        field_uri: PathToElement::FieldURI {
                            field_URI: "item:DateTimeReceived".to_owned(),
                        },
                    },
                }),
                parent_folder_ids: vec![BaseFolderId::FolderId {
                    id: ews_id,
                    change_key: None,
                }],
                query_string: (!query.is_empty()).then(|| QueryString {
                    value: query.clone(),
                }),
            })
            .await?;
        let root = response.root_folder;
        let total = root.total_items_in_view.unwrap_or(0) as u32;
        let returned = root.items.inner.len() as u32;
        let last = root
            .includes_last_item_in_range
            .unwrap_or(returned < wanted as u32);
        for item in root.items.inner {
            let Some(item_id) = item
                .inner_message()
                .and_then(|message| message.item_id.as_ref())
                .map(|id| id.id.clone())
            else {
                continue;
            };
            let kept = {
                let item_id = item_id.clone();
                ctx.db
                    .read(move |conn| repo::ews::message_for_item(conn, account_id, &item_id))
                    .await?
            };
            if let Some(message_id) = kept {
                message_ids.push(message_id);
                continue;
            }
            if stored >= limit {
                more = true;
                continue;
            }
            if fetch_message(ctx, config, &client, folder, &item_id, None, true).await? {
                stored += 1;
            }
            let message_id = {
                let item_id = item_id.clone();
                ctx.db
                    .read(move |conn| repo::ews::message_for_item(conn, account_id, &item_id))
                    .await?
            };
            if let Some(message_id) = message_id {
                message_ids.push(message_id);
            }
        }
        let next = offset.saturating_add(returned);
        if !last && returned > 0 && next < total {
            next_below.push((folder.id, next));
            more = true;
        }
    }
    let mut seen = std::collections::HashSet::new();
    message_ids.retain(|id| seen.insert(*id));
    Ok(ServerHits {
        message_ids,
        next: more.then(|| crate::models::ServerSearchCursor {
            below: next_below,
            ..cursor.clone()
        }),
    })
}

fn new_original_path(ctx: &SyncCtx, account_id: i64) -> std::path::PathBuf {
    const ORIGINAL_SUFFIX: &str = ".eml";
    ctx.paths
        .mail_dir(account_id)
        .join(format!("{:032x}{ORIGINAL_SUFFIX}", rand::random::<u128>()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    #[test]
    fn well_known_folder_names_have_roles() {
        assert_eq!(role_for_name("Inbox"), Some(roles::INBOX));
        assert_eq!(role_for_name("Sent Items"), Some(roles::SENT));
        assert_eq!(role_for_name("Deleted Items"), Some(roles::TRASH));
        assert_eq!(role_for_name("Junk Email"), Some(roles::SPAM));
        assert_eq!(role_for_name("AI"), None);
    }

    fn ews_folder(name: &str, class: Option<&str>) -> Folder {
        Folder::Folder {
            folder_id: Some(ews::FolderId {
                id: "id".into(),
                change_key: None,
            }),
            parent_folder_id: None,
            folder_class: class.map(str::to_owned),
            display_name: Some(name.into()),
            total_count: None,
            child_folder_count: None,
            extended_property: None,
            unread_count: None,
        }
    }

    #[test]
    fn only_mail_folders_become_entries() {
        assert!(folder_entry(&ews_folder("Inbox", Some("IPF.Note"))).is_some());
        assert!(folder_entry(&ews_folder("Journal", Some("IPF.Journal"))).is_none());
        assert!(folder_entry(&ews_folder("Yammer Root", Some("IPF"))).is_none());
        assert!(
            folder_entry(&ews_folder(
                "Conversation History",
                Some("IPF.Note.Microsoft.Conversation")
            ))
            .is_none()
        );
        // A server that leaves the class out keeps its folder.
        assert!(folder_entry(&ews_folder("Mystery", None)).is_some());
    }

    fn entry(ews_id: &str, name: &str, parent: Option<&str>) -> FolderEntry {
        FolderEntry {
            ews_id: ews_id.to_owned(),
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
        }
    }

    #[test]
    fn a_folder_that_gains_a_parent_keeps_its_row() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        // The first sync stored the folder flat, before parents were read.
        let flat = repo::folders::upsert_discovered(
            &conn,
            1,
            "2026",
            Some("/"),
            None,
            true,
            repo::folders::FolderPermissions::FULL,
        )
        .unwrap();
        repo::ews::set_folder(&conn, 1, "A1", flat).unwrap();

        upsert_folders(
            &conn,
            1,
            vec![
                entry("A2", "Archive", None),
                entry("A1", "2026", Some("A2")),
            ],
        )
        .unwrap();

        let archive = repo::folders::list(&conn, Some(1))
            .unwrap()
            .into_iter()
            .find(|folder| folder.path == "Archive")
            .unwrap();
        let moved = repo::folders::get(&conn, flat).unwrap().unwrap();
        assert_eq!(moved.path, "Archive/2026");
        assert_eq!(moved.parent_id, Some(archive.id));
        assert_eq!(
            repo::ews::folder_local_id(&conn, 1, "A1").unwrap(),
            Some(flat)
        );
        assert!(!repo::folders::path_exists(&conn, 1, "2026").unwrap());
    }

    #[test]
    fn a_folder_whose_parent_is_unknown_is_left_out() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        upsert_folders(&conn, 1, vec![entry("B1", "Orphan", Some("gone"))]).unwrap();
        assert!(
            !repo::folders::list(&conn, Some(1))
                .unwrap()
                .iter()
                .any(|folder| folder.path == "Orphan")
        );
    }
}
