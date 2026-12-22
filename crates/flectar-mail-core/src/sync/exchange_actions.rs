//! Changes to an Exchange account's mail, queued here and carried out over
//! Microsoft Graph and Exchange Web Services (#809), and EWS sends.
//!
//! EWS gives an item a new id when it moves, so a message's id here is
//! the one the server has it under as long as each move it makes records
//! the id that comes back. A message the server no longer has under that
//! id was deleted or moved elsewhere, as on another device: it's forgotten
//! here, and its folder's sync brings it back from wherever it is now.
//! Graph keeps the same id across moves, so a queued deletion must also
//! match the folder the user acted on.
//!
//! Nothing marked read here sends the read receipt its sender asked for:
//! the app asks the user first, and sends its own (see
//! [`crate::exchange::changes`]).

use super::exchange::Mailbox;
use crate::db::repo::{self, actions::PendingAction, ews::TreeFolder};
use crate::error::{CoreError, Result};
use crate::exchange::changes::{CHANGED_MOST, FolderRef, Marks, Saved};
use crate::exchange::{BeforeSend, Client, Problem};
use crate::models::{AccountConfig, roles};
use crate::sync::engine::SyncCtx;

/// What Exchange answers for an item it doesn't have under the id given.
const ITEM_NOT_FOUND: &str = "ErrorItemNotFound";
/// What it answers for a folder it doesn't have.
const FOLDER_NOT_FOUND: &str = "ErrorFolderNotFound";
/// What it answers when a read receipt that was to be taken back was never
/// asked for, or already went.
const RECEIPT_NOT_PENDING: &str = "ErrorReadReceiptNotPending";
/// What it answers for mail sent as an address the account may not send
/// as.
const SEND_AS_DENIED: &str = "ErrorSendAsDenied";
/// What it answers for a folder named as another in the same folder is.
const FOLDER_EXISTS: &str = "ErrorFolderExists";

/// Carries out `action` on the account's mailbox.
pub(crate) async fn execute(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    action: &PendingAction,
) -> Result<()> {
    let marks = |read, flagged| Marks { read, flagged };
    match action.kind.as_str() {
        "mark_read" => mark(ctx, client, action, Marks::READ).await,
        "mark_unread" => mark(ctx, client, action, marks(Some(false), None)).await,
        "star" => mark(ctx, client, action, marks(None, Some(true))).await,
        "unstar" => mark(ctx, client, action, marks(None, Some(false))).await,
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" => {
            move_message(ctx, config, client, action).await
        }
        "delete_permanently" | "remove_transferred" => delete(ctx, client, action).await,
        "empty_trash" => empty_trash(ctx, config, client, action).await,
        "mark_folder_read" => mark_folder_read(ctx, config, client, action).await,
        "read_receipt" => read_receipt(ctx, config, client, action).await,
        // Exchange has no labels of an account's own, as Gmail and JMAP
        // keywords are: they stay this device's, as on IMAP servers that
        // keep no keywords. Tabs are this device's alone.
        "add_label" | "remove_label" | "snooze" | "unsnooze" | "show_in" => Ok(()),
        other => {
            tracing::warn!("Exchange: unknown action kind {other}");
            Ok(())
        }
    }
}

/// The id the server has the message `message_id` under, or `None` when it
/// has none: the message was only ever here, as a draft, or is gone. Mail
/// this device sent whose copy in Sent Items wasn't met yet is found there
/// by its Message-ID, and the change waits while the server files it.
async fn server_id(ctx: &SyncCtx, client: &Mailbox, message_id: i64) -> Result<Option<String>> {
    let Some(found) = ctx
        .db
        .read(move |conn| repo::ews::server_message(conn, message_id))
        .await?
    else {
        return Ok(None);
    };
    if let Some(id) = found.ews_id {
        return Ok(Some(id));
    }
    let (true, Some(rfc_id)) = (found.is_outgoing, found.message_id) else {
        return Ok(None);
    };
    let ids = match client {
        Mailbox::Ews(client) => client
            .with_message_id(FolderRef::Distinguished("sentitems"), &rfc_id)
            .await?
            .map_err(|problem| client.refusal(problem))?,
        Mailbox::Graph(graph) => graph.sent_ids(&rfc_id).await?,
    };
    // Copies of one message share its Message-ID: one alone is this one.
    let mut ids = ids.into_iter();
    let id = match (ids.next(), ids.next()) {
        (Some(id), None) => id,
        (None, _) => {
            return Err(CoreError::Exchange(
                "the sent message isn't in Sent Items on the server yet".into(),
            ));
        }
        (Some(_), Some(_)) => return Ok(None),
    };
    let account_id = found.account_id;
    let adopted = ctx
        .db
        .write({
            let id = id.clone();
            move |conn| repo::ews::adopt(conn, account_id, message_id, &id)
        })
        .await?;
    Ok(adopted.then_some(id))
}

/// Forgets the message `message_id`, which the server no longer has under
/// the id it was known by.
async fn forget(ctx: &SyncCtx, message_id: i64) -> Result<()> {
    let removed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let removed = repo::ews::forget(&tx, message_id)?;
            for thread_id in &removed.thread_ids {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    crate::sync::exchange::publish(ctx, removed.thread_ids, removed.paths).await;
    Ok(())
}

/// `Ok` once a change to the message `message_id` is moot as the server no
/// longer has it, which forgets it here, or the error `problem` stands for.
async fn moot_or_failed(
    ctx: &SyncCtx,
    client: &Client,
    message_id: i64,
    problem: Problem,
) -> Result<()> {
    if problem.code() == ITEM_NOT_FOUND {
        tracing::info!(
            message_id,
            "Exchange: the message is gone from the server; forgetting it"
        );
        forget(ctx, message_id).await
    } else {
        Err(client.refusal(problem))
    }
}

async fn mark(ctx: &SyncCtx, client: &Mailbox, action: &PendingAction, marks: Marks) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    let Some(id) = server_id(ctx, client, message_id).await? else {
        return Ok(());
    };
    let client = match client {
        Mailbox::Ews(client) => client,
        Mailbox::Graph(graph) => {
            return match first(graph.mark(&[(id, marks)]).await?)? {
                Err(CoreError::NotFound(_)) => forget(ctx, message_id).await,
                result => result,
            };
        }
    };
    match first(client.mark_items(&[(id, marks)]).await?)? {
        Ok(()) => Ok(()),
        Err(problem) => moot_or_failed(ctx, client, message_id, problem).await,
    }
}

async fn move_message(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    action: &PendingAction,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    let target = action.payload["targetFolderId"]
        .as_i64()
        .ok_or_else(|| CoreError::NotFound("the folder of a queued move".into()))?;
    let account_id = config.id;
    let target_id = ctx
        .db
        .read(move |conn| repo::ews::folder_ews_id(conn, account_id, target))
        .await?
        .ok_or_else(|| CoreError::NotFound("the folder to move the message to".into()))?;
    let Some(id) = server_id(ctx, client, message_id).await? else {
        return Ok(());
    };
    let new_id = match client {
        Mailbox::Ews(client) => match first(
            client
                .move_items(std::slice::from_ref(&id), FolderRef::Id(&target_id))
                .await?,
        )? {
            Ok(new_id) => new_id,
            Err(problem) => return moot_or_failed(ctx, client, message_id, problem).await,
        },
        // A missing destination can also give 404. Keep the local message
        // until delta sync establishes what happened.
        Mailbox::Graph(graph) => {
            let ids = std::slice::from_ref(&id);
            Some(first(graph.move_messages(ids, &target_id).await?)??)
        }
    };
    let removed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let removed = repo::ews::moved(&tx, account_id, message_id, &id, new_id.as_deref())?;
            for thread_id in &removed.thread_ids {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    crate::sync::exchange::publish(ctx, removed.thread_ids, removed.paths).await;
    Ok(())
}

/// Removes the local copy only after the server confirms the deletion.
async fn delete(ctx: &SyncCtx, client: &Mailbox, action: &PendingAction) -> Result<()> {
    let Some(message_id) = action.message_id else {
        // A draft this device sent, whose copy in Drafts goes once it
        // went out. The message here is the sent one now.
        if let Some(id) = action.payload["ewsId"].as_str() {
            match client {
                Mailbox::Graph(graph) => graph.delete_draft(id).await?,
                Mailbox::Ews(ews) => delete_ews_item(ews, id).await?,
            }
        }
        return Ok(());
    };
    if let Some(id) = server_id(ctx, client, message_id).await? {
        match client {
            Mailbox::Ews(ews) => delete_ews_item(ews, &id).await?,
            Mailbox::Graph(graph) => {
                return delete_graph_item(ctx, graph, action, message_id, id).await;
            }
        }
    }
    crate::sync::finish_permanent_delete(ctx, Some(message_id)).await
}

async fn delete_graph_item(
    ctx: &SyncCtx,
    graph: &crate::graph::mail::Mail,
    action: &PendingAction,
    message_id: i64,
    id: String,
) -> Result<()> {
    let source = action.payload["folderId"]
        .as_i64()
        .ok_or_else(|| CoreError::NotFound("source folder of a queued deletion".into()))?;
    let account_id = action.account_id;
    let transferred = action.kind == "remove_transferred";
    let folder = ctx
        .db
        .read(move |conn| {
            repo::ews::graph_delete_source(conn, account_id, message_id, source, transferred)
        })
        .await?
        .ok_or_else(|| CoreError::NotFound("message in the original folder".into()))?;
    let ids = std::slice::from_ref(&id);
    let Some(parent) = first(graph.delete_permanently(&folder, ids).await?)?? else {
        return crate::sync::finish_permanent_delete(ctx, Some(message_id)).await;
    };

    let thread = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let thread =
                repo::ews::reconcile_graph_move(&tx, account_id, message_id, source, &id, &parent)?;
            tx.commit()?;
            Ok(thread)
        })
        .await?;
    if let Some(thread) = thread {
        crate::sync::exchange::publish(ctx, vec![thread], Vec::new()).await;
    }
    Ok(())
}

/// Deletes the item `id`, unless it's gone already.
async fn delete_ews_item(client: &Client, id: &str) -> Result<()> {
    match first(client.delete_items(&[id.to_owned()]).await?)? {
        Ok(()) => Ok(()),
        Err(problem) if problem.code() == ITEM_NOT_FOUND => Ok(()),
        Err(problem) => Err(client.refusal(problem)),
    }
}

async fn empty_trash(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    action: &PendingAction,
) -> Result<()> {
    let folder_id = action.payload["folderId"]
        .as_i64()
        .ok_or_else(|| CoreError::NotFound("Trash folder for queued purge".into()))?;
    let account_id = config.id;
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("Trash folder".into()))?;
    if folder.account_id != account_id || folder.role.as_deref() != Some(roles::TRASH) {
        return Err(CoreError::Other(
            "queued Trash folder does not match this account".into(),
        ));
    }
    let snapshot_ids = crate::sync::snapshot_trash_ids(ctx, account_id).await?;
    if let Some(trash) = ctx
        .db
        .read(move |conn| repo::ews::folder_ews_id(conn, account_id, folder_id))
        .await?
    {
        match client {
            Mailbox::Graph(graph) => graph.empty_trash().await?,
            Mailbox::Ews(client) => match client.empty_folder(FolderRef::Id(&trash)).await? {
                Ok(()) => {}
                Err(problem) if problem.code() == FOLDER_NOT_FOUND => {}
                Err(problem) => return Err(client.refusal(problem)),
            },
        }
    }
    crate::sync::finish_empty_trash(ctx, account_id, snapshot_ids).await
}

/// Marks read the mail of a folder that the server received before the
/// user asked, as JMAP's does: mail that came in since stays unread.
async fn mark_folder_read(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    action: &PendingAction,
) -> Result<()> {
    let Some(folder_id) = action.payload["folderId"].as_i64() else {
        return Ok(());
    };
    let before = action.payload["before"]
        .as_i64()
        .unwrap_or_else(crate::models::now_ms);
    let account_id = config.id;
    // The folder went away since: nothing of it is left to mark.
    let Some(folder) = ctx
        .db
        .read(move |conn| repo::ews::folder_ews_id(conn, account_id, folder_id))
        .await?
    else {
        return Ok(());
    };
    let client = match client {
        Mailbox::Graph(graph) => return graph.mark_folder_read(&folder, before).await,
        Mailbox::Ews(client) => client,
    };
    let mut previous = Vec::new();
    loop {
        let ids = match client
            .unread_before(FolderRef::Id(&folder), before, CHANGED_MOST)
            .await?
        {
            Ok(ids) => ids,
            Err(problem) if problem.code() == FOLDER_NOT_FOUND => return Ok(()),
            Err(problem) => return Err(client.refusal(problem)),
        };
        if ids.is_empty() {
            return Ok(());
        }
        // A server that answers with what it was just asked to mark isn't
        // marking: stop rather than ask forever.
        if ids == previous {
            return Err(CoreError::Exchange(
                "the server still lists the messages it was asked to mark read".into(),
            ));
        }
        let read = ids.iter().map(|id| (id.clone(), Marks::READ));
        for outcome in client.mark_items(&read.collect::<Vec<_>>()).await? {
            match outcome {
                Ok(()) => {}
                Err(problem) if problem.code() == ITEM_NOT_FOUND => {}
                Err(problem) => return Err(client.refusal(problem)),
            }
        }
        previous = ids;
    }
}

/// Records the user's answer to a read receipt: the server takes back the
/// receipt it would send when another client marks the message read, and
/// the receipt agreed to goes out from here.
async fn read_receipt(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
    action: &PendingAction,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    if let Some(id) = server_id(ctx, client, message_id).await? {
        match client {
            Mailbox::Graph(graph) => match graph.decline_receipt(&id).await {
                Ok(()) | Err(CoreError::NotFound(_)) => {}
                Err(error) => return Err(error),
            },
            Mailbox::Ews(client) => match client.suppress_read_receipt(&id).await? {
                Ok(()) => {}
                Err(problem) if matches!(problem.code(), RECEIPT_NOT_PENDING | ITEM_NOT_FOUND) => {}
                Err(problem) => return Err(client.refusal(problem)),
            },
        }
    }
    if !action.payload["send"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let user_agreed = action.payload["userAgreed"].as_bool().unwrap_or(false);
    let Some(receipt) =
        crate::read_receipts::prepare(ctx, config.id, message_id, user_agreed).await?
    else {
        return Ok(());
    };
    // A receipt that may have gone isn't sent again, as over SMTP, and
    // needs no note to say so.
    let nothing = || -> crate::smtp::BeforeEnd { Box::pin(async { Ok(()) }) };
    let client = match client {
        Mailbox::Graph(graph) => return graph.send(&receipt.raw, &nothing).await,
        Mailbox::Ews(client) => client,
    };
    match client.send_read_receipt(&receipt.raw, &nothing).await? {
        Ok(()) => Ok(()),
        Err(problem) => Err(client.send_failure(problem)),
    }
}

/// How the server took a message to send.
pub(crate) enum Submitted {
    Accepted,
    /// The account may not send as the message's sender; the server's
    /// words.
    SenderRefused(String),
}

/// Sends the account's message `raw` to `recipients`, the addresses in it
/// and those it leaves out, as Bcc, and files it in Sent Items. `before`
/// notes that it may go out from here on, so it's never sent twice.
pub(crate) async fn submit(
    ctx: &SyncCtx,
    config: &AccountConfig,
    raw: &[u8],
    recipients: &[String],
    before: BeforeSend<'_>,
) -> Result<Submitted> {
    // Bcc goes beside the message rather than in it, as mail clients send
    // it over EWS: whoever its fields leave out.
    let headers = crate::mime::parse_header_block(raw)?;
    let shown = headers
        .to
        .iter()
        .chain(&headers.cc)
        .map(|address| address.email.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    let mut bcc: Vec<String> = Vec::new();
    for recipient in recipients {
        let lower = recipient.to_ascii_lowercase();
        if !shown.contains(&lower) && !bcc.contains(&lower) {
            bcc.push(lower);
        }
    }
    let mime = crate::mail_security::without_bcc_for_delivery(raw)?;
    let client = crate::sync::exchange::connect(ctx, config).await?;
    match client.send_message(&mime, &bcc, before).await? {
        Ok(()) => Ok(Submitted::Accepted),
        Err(problem) if problem.code() == SEND_AS_DENIED => {
            Ok(Submitted::SenderRefused(client.error(problem).to_string()))
        }
        Err(problem) => Err(client.send_failure(problem)),
    }
}

/// What became of a message uploaded to a folder.
pub(crate) enum Upload {
    Saved,
    /// The folder has it already.
    Present,
    /// The server refused it, for the reason given.
    Refused(String),
}

/// Uploads the message `raw` to the folder `folder`, as mail that came in
/// or went out, unless the folder has one of its Message-ID already.
pub(crate) async fn upload(
    client: &Client,
    folder: &str,
    raw: &[u8],
    message_id: Option<&str>,
    saved: Saved,
) -> Result<Upload> {
    if let Some(message_id) = message_id {
        let found = client
            .with_message_id(FolderRef::Id(folder), message_id)
            .await?
            .map_err(|problem| client.refusal(problem))?;
        if !found.is_empty() {
            return Ok(Upload::Present);
        }
    }
    match client.save_mime(FolderRef::Id(folder), raw, saved).await? {
        Ok(_) => Ok(Upload::Saved),
        Err(problem) => match client.refusal(problem) {
            CoreError::ExchangeRefused(reason) => Ok(Upload::Refused(reason)),
            error => Err(error),
        },
    }
}

/// `work` with the account's server timeout (#252), for what the app asks
/// of the server outside the account's sync.
async fn for_account<F: std::future::Future>(config: &AccountConfig, work: F) -> F::Output {
    crate::net::timeouts::scope(config.settings.connection.server_timeout(), work).await
}

/// Makes a folder of mail named `name` on the account's server, in its
/// folder `parent` or at the top, and returns how the server's tree has it.
pub(crate) async fn create_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    parent: Option<&str>,
    name: &str,
) -> Result<TreeFolder> {
    for_account(config, create_folder_in(ctx, config, parent, name)).await
}

async fn create_folder_in(
    ctx: &SyncCtx,
    config: &AccountConfig,
    parent: Option<&str>,
    name: &str,
) -> Result<TreeFolder> {
    let client = match Mailbox::open(ctx, config).await? {
        Mailbox::Graph(graph) => return graph.create_folder(parent, name).await,
        Mailbox::Ews(client) => client,
    };
    let parent = match parent {
        Some(id) => FolderRef::Id(id),
        None => FolderRef::Distinguished("msgfolderroot"),
    };
    let id = match client.create_folder(parent, name).await? {
        Ok(id) => id,
        Err(problem) if problem.code() == FOLDER_EXISTS => return Err(crate::folder_exists()),
        Err(problem) => return Err(client.refusal(problem)),
    };
    let info = first(client.folders(&[id]).await?)?.map_err(|problem| client.error(problem))?;
    Ok(TreeFolder {
        ews_id: info.id,
        parent_id: info.parent_id,
        name: info.name,
        mail: info.mail,
        hidden: info.hidden,
    })
}

/// Renames the account's folder `id` on its server to `name`.
pub(crate) async fn rename_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    id: &str,
    name: &str,
) -> Result<()> {
    for_account(config, async {
        let client = match Mailbox::open(ctx, config).await? {
            Mailbox::Graph(graph) => return graph.rename_folder(id, name).await,
            Mailbox::Ews(client) => client,
        };
        match client.rename_folder(id, name).await? {
            Ok(()) => Ok(()),
            Err(problem) if problem.code() == FOLDER_EXISTS => Err(crate::folder_exists()),
            Err(problem) => Err(client.refusal(problem)),
        }
    })
    .await
}

/// Deletes the account's folder `id` from its server, with the folders and
/// mail in it, unless it's gone already.
pub(crate) async fn delete_folder(ctx: &SyncCtx, config: &AccountConfig, id: &str) -> Result<()> {
    for_account(config, async {
        let client = match Mailbox::open(ctx, config).await? {
            Mailbox::Graph(graph) => return graph.delete_folder(id).await,
            Mailbox::Ews(client) => client,
        };
        match client.delete_folder(id).await? {
            Ok(()) => Ok(()),
            Err(problem) if problem.code() == FOLDER_NOT_FOUND => Ok(()),
            Err(problem) => Err(client.refusal(problem)),
        }
    })
    .await
}

/// The one outcome of a request about one item.
fn first<T>(outcomes: Vec<T>) -> Result<T> {
    outcomes
        .into_iter()
        .next()
        .ok_or_else(|| CoreError::Exchange("the server answered no request".into()))
}
