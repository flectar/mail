//! Archiving by date: the folders for years and months in an Archive.
//!
//! Archived mail goes to the folder for its date at once if there is one.
//! Otherwise it goes to the Archive, and its queued move notes the folders it
//! wants. The queue makes them on the server before the move goes out, and
//! has the move go there. A server that refuses one gets the mail into the
//! Archive.

use std::collections::HashSet;

use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    CHANGES_AT_ONCE, Core,
    db::repo::{self, actions::PendingAction, folders::Folder},
    error::{CoreError, Result},
    events::CoreEvent,
    imap::{self, Session},
    jmap::{self, client::ConnectedClient},
    models::{AccountConfig, AccountSettings, MailProtocol, now_ms, roles},
    queue::MAX_SLICE_DURATION,
    sync::{
        engine::SyncCtx,
        exchange::{self, Mailbox},
        exchange_actions,
    },
};

/// How often the queue tries to make a folder when the connection breaks
/// over it or the server can't right now, before all mail that waits for one
/// goes to the Archive instead.
const MOST_TRIES: i64 = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// The start of 1980. Dates before it come from clocks that weren't set.
const FIRST_DATE: i64 = 315_532_800_000;

/// Which folders an account's archived mail goes to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArchiveBy {
    /// The Archive itself.
    #[default]
    OneFolder,
    /// One in it for the year of the message.
    Year,
    /// One for the month, in the one for the year.
    Month,
}

impl ArchiveBy {
    /// The names of the folders in the Archive that mail of `date` goes to,
    /// outermost first.
    fn names(self, date: i64) -> Vec<String> {
        // A date out of the calendar's range has no year to file it under.
        let Some(date) = chrono::DateTime::from_timestamp_millis(date) else {
            return Vec::new();
        };
        let date = date.with_timezone(&chrono::Local);
        let year = || date.format("%Y").to_string();
        match self {
            Self::OneFolder => Vec::new(),
            Self::Year => vec![year()],
            Self::Month => vec![year(), date.format("%Y-%m").to_string()],
        }
    }
}

/// What an account does with archived mail, and how that goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveChoice {
    pub by: ArchiveBy,
    /// Why the server last refused to make a folder for it.
    pub refused: Option<String>,
}

/// The date a message is filed under: its own, as lists show it, or when it
/// arrived if its sender's clock was wrong.
fn filing_date(date: i64, arrived: Option<i64>) -> i64 {
    let arrived = arrived
        .filter(|arrived| *arrived >= FIRST_DATE)
        .unwrap_or_else(now_ms);
    if date < FIRST_DATE || date > arrived.saturating_add(DAY_MS) {
        arrived
    } else {
        date
    }
}

/// Where an account that divides its Archive puts archived mail.
pub(crate) struct Filing {
    archive: Folder,
    by: ArchiveBy,
    /// Its folders are on this device alone.
    on_device: bool,
}

impl Filing {
    pub(crate) fn of(conn: &Connection, account_id: i64) -> Result<Option<Self>> {
        // Gmail archives mail by taking its Inbox label off.
        let Some(account) = repo::accounts::get_config(conn, account_id)?.filter(|account| {
            account.settings.archive_by != ArchiveBy::OneFolder
                && account.mail_protocol != MailProtocol::Gmail
        }) else {
            return Ok(None);
        };
        let archive = repo::folders::destination(conn, account_id, roles::ARCHIVE)?;
        Ok(archive.map(|archive| Self {
            archive,
            by: account.settings.archive_by,
            on_device: account.mail_protocol == MailProtocol::Pop3,
        }))
    }

    /// The folder that `message_id` goes to now, and the names of the folders
    /// it is to go to once the server has them, if it doesn't yet.
    pub(crate) fn place(&self, tx: &Transaction, message_id: i64) -> Result<(i64, Vec<String>)> {
        let (date, arrived) = tx.query_row(
            "SELECT date, internal_date FROM messages WHERE id = ?1",
            [message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let names = self.by.names(filing_date(date, arrived));
        let mut folder = self.archive.clone();
        for name in &names {
            folder = match repo::folders::child(tx, &folder, name)? {
                Some(child) => child,
                None if self.on_device => {
                    let parent = Some((folder.id, folder.path.as_str()));
                    let made = crate::insert_device_folder(tx, folder.account_id, parent, name)?;
                    existing(repo::folders::get(tx, made)?)?
                }
                None => return Ok((self.archive.id, names)),
            };
        }
        // One that takes no mail is as good as refused.
        let folder = if takes_mail(&folder) {
            folder.id
        } else {
            self.archive.id
        };
        Ok((folder, Vec::new()))
    }
}

fn takes_mail(folder: &Folder) -> bool {
    folder.selectable && folder.mail_rights.add
}

fn existing(folder: Option<Folder>) -> Result<Folder> {
    folder.ok_or_else(|| CoreError::NotFound("the folder just made".into()))
}

/// Notes the folders that the queued move `action_id` wants.
pub(crate) fn want(conn: &Connection, action_id: i64, names: &[String]) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.archiveIn', json(?2))
         WHERE id = ?1",
        params![action_id, serde_json::to_string(names)?],
    )?;
    Ok(())
}

/// Leaves out of `due` what waits for [`make_folders`], and what comes after
/// it for the same message. All that isn't about one message keeps its place
/// behind them.
pub(crate) fn without_waiting(due: Vec<PendingAction>) -> Vec<PendingAction> {
    let mut waiting = HashSet::new();
    let mut ready = Vec::with_capacity(due.len());
    for action in due {
        if !action.payload["archiveIn"].is_null() {
            waiting.insert(action.message_id);
        }
        if action.message_id.is_none() && !waiting.is_empty() {
            break;
        }
        if !waiting.contains(&action.message_id) {
            ready.push(action);
        }
    }
    ready
}

/// The connection of the queue that makes the folders.
pub(crate) enum Server<'a> {
    Imap(&'a mut Session),
    Jmap(&'a ConnectedClient),
    Exchange(&'a Mailbox),
}

/// SQL over `pending_actions` for the waiting moves of account ?1 that want
/// folders.
const WAITING: &str = "account_id = ?1 AND state = 'pending' AND kind = 'archive'
    AND json_type(payload, '$.archiveIn') = 'array'";

/// Makes the folders that the account's waiting moves want, and has the moves
/// go there, but leaves the later half of the turn that `ends` to what else
/// goes out. It gets to some of them in each turn. An error is one that
/// everything waits for, such as a broken connection. Returns whether any
/// waited.
pub(crate) async fn make_folders(
    ctx: &SyncCtx,
    config: &AccountConfig,
    mut server: Server<'_>,
    ends: Instant,
) -> Result<bool> {
    let account_id = config.id;
    let any = ctx.db.read(move |conn| any_waits(conn, account_id));
    if !any.await? {
        return Ok(false);
    }
    // Mail that goes elsewhere by now needs none.
    ctx.db
        .write(move |conn| forget_moved_on(conn, account_id))
        .await?;
    let wanted = ctx
        .db
        .read(move |conn| wanted(conn, account_id, now_ms()))
        .await?;
    for (made, list) in wanted.into_iter().enumerate() {
        if made > 0 && Instant::now() + MAX_SLICE_DURATION / 2 >= ends {
            break;
        }
        let names: Vec<String> = serde_json::from_str(&list)?;
        let error = match folder_for(ctx, config, &mut server, &names).await {
            Ok(folder) => {
                send_all_to(ctx, account_id, list, folder).await?;
                continue;
            }
            Err(error) => error,
        };
        let waits = waits(&error);
        let given_up = match waits {
            Waits::No => true,
            Waits::Unreached => false,
            Waits::ForNow => {
                let list = list.clone();
                ctx.db
                    .write(move |conn| out_of_tries(conn, account_id, &list))
                    .await?
            }
        };
        if given_up {
            tracing::warn!(account_id, %error, "no folder by date, mail goes to the Archive");
            let message = error.to_string();
            // Otherwise each folder would have its tries on a server that
            // can't make any, and nothing else gets through meanwhile.
            let all = !matches!(waits, Waits::No);
            ctx.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    tx.execute(
                        &format!(
                            "UPDATE pending_actions SET payload = json_remove(payload, '$.archiveIn')
                             WHERE {WAITING}
                               AND (?3 OR json_extract(payload, '$.archiveIn') = ?2)"
                        ),
                        params![account_id, list, all],
                    )?;
                    change_settings(&tx, account_id, |settings| {
                        settings.archive_refused = Some(message);
                    })?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        if !matches!(waits, Waits::No) {
            return Err(error);
        }
    }
    Ok(true)
}

/// What an error over a folder means for the mail.
#[derive(Clone, Copy)]
enum Waits {
    /// The server doesn't make the folder.
    No,
    /// The server was not asked, or asks to wait.
    Unreached,
    /// The connection broke, or the server can't right now. It could be so
    /// each time.
    ForNow,
}

fn waits(error: &CoreError) -> Waits {
    match error {
        CoreError::NotConnected(_)
        | CoreError::Offline
        | CoreError::NeedsReauth
        | CoreError::Auth(_)
        | CoreError::RateLimited { .. }
        | CoreError::CredentialStoreUnavailable(_)
        | CoreError::Keyring(_)
        | CoreError::Db(_)
        | CoreError::StoreDamaged { .. }
        | CoreError::Io(_) => Waits::Unreached,
        CoreError::ImapRefused(reply) if imap::refused_for_now(reply) => Waits::ForNow,
        CoreError::ImapRefused(_) | CoreError::JmapRefused(_) | CoreError::ExchangeRefused(_) => {
            Waits::No
        }
        // JMAP and Exchange tell what they refuse from what else went wrong,
        // such as JMAP's serverUnavailable (RFC 8620 section 3.6.2).
        CoreError::Network(_) | CoreError::Jmap(_) | CoreError::Exchange(_) => Waits::ForNow,
        error if crate::queue::is_connection_failure(&error.to_string()) => Waits::ForNow,
        _ => Waits::No,
    }
}

/// Whether the server turned down a JMAP or Exchange request, for good or for
/// now.
fn answered(error: &CoreError) -> bool {
    match waits(error) {
        Waits::No => true,
        Waits::Unreached => false,
        Waits::ForNow => matches!(error, CoreError::Jmap(_) | CoreError::Exchange(_)),
    }
}

pub(crate) fn any_waits(conn: &Connection, account_id: i64) -> Result<bool> {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM pending_actions WHERE {WAITING})");
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([account_id], |row| row.get(0))?)
}

/// The lists of folders that the account's waiting moves want. Those with a
/// move that can go out `now` come first, then the oldest.
fn wanted(conn: &Connection, account_id: i64, now: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT json_extract(payload, '$.archiveIn') FROM pending_actions
         WHERE {WAITING} GROUP BY 1
         ORDER BY MAX((not_before IS NULL OR not_before <= ?2) AND {}) DESC, MIN(id)",
        repo::actions::may_run_sql("?1", "?2")
    ))?;
    Ok(stmt
        .query_map([account_id, now], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Has the mail that was moved on since go through the Archive only.
fn forget_moved_on(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions SET payload = json_remove(payload, '$.archiveIn')
             WHERE {WAITING}
               AND NOT EXISTS (SELECT 1 FROM messages m
                               WHERE m.id = pending_actions.message_id
                                 AND m.folder_id = json_extract(pending_actions.payload,
                                                                '$.targetFolderId'))"
        ),
        [account_id],
    )?;
    Ok(())
}

/// Counts a try to make the folders of `list`. Returns whether it was the
/// last.
fn out_of_tries(conn: &Connection, account_id: i64, list: &str) -> Result<bool> {
    let of_list = format!("{WAITING} AND json_extract(payload, '$.archiveIn') = ?2");
    conn.execute(
        &format!(
            "UPDATE pending_actions
             SET payload = json_set(payload, '$.archiveTries',
                                    COALESCE(json_extract(payload, '$.archiveTries'), 0) + 1)
             WHERE {of_list}"
        ),
        params![account_id, list],
    )?;
    Ok(conn.query_row(
        &format!(
            "SELECT COALESCE(MAX(json_extract(payload, '$.archiveTries')), 0) >= {MOST_TRIES}
             FROM pending_actions WHERE {of_list}"
        ),
        params![account_id, list],
        |row| row.get(0),
    )?)
}

/// Has the waiting moves that want the folders of `list` go to `folder`, the
/// innermost of them, and files their mail there here too.
async fn send_all_to(ctx: &SyncCtx, account_id: i64, list: String, folder: i64) -> Result<()> {
    let mut threads = Vec::new();
    loop {
        let list = list.clone();
        let (sent, theirs) = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let sent = send_some_to(&tx, account_id, &list, folder)?;
                tx.commit()?;
                Ok(sent)
            })
            .await?;
        threads.extend(theirs);
        if sent < CHANGES_AT_ONCE {
            break;
        }
    }
    let synced_again = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let folder = existing(repo::folders::get(&tx, folder)?)?;
            let mut settings = existing_account(&tx, account_id)?.settings;
            settings.archive_refused = None;
            // One of this name could have been left out of sync before.
            let synced_again =
                repo::folders::sync_again(&tx, &folder, &mut settings.unsynced_folders)?;
            repo::accounts::set_settings(&tx, account_id, &settings)?;
            tx.commit()?;
            Ok(synced_again.then_some(settings))
        })
        .await?;
    if let Some(settings) = synced_again {
        // Agents wait for the sync that brings the folder's mail.
        ctx.sync_baseline.changed(account_id);
        ctx.tell_worker(account_id, settings).await;
    }
    ctx.bus.emit(CoreEvent::MailUpdated {
        thread_ids: threads,
    });
    Ok(())
}

/// [`send_all_to`] for some of them. Returns how many, and the conversations
/// of the mail that went along here.
fn send_some_to(
    tx: &Transaction,
    account_id: i64,
    list: &str,
    folder: i64,
) -> Result<(usize, Vec<i64>)> {
    let moves = tx
        .prepare_cached(&format!(
            "SELECT id, message_id, thread_id, payload FROM pending_actions
             WHERE {WAITING} AND json_extract(payload, '$.archiveIn') = ?2
             ORDER BY id LIMIT ?3"
        ))?
        .query_map(params![account_id, list, CHANGES_AT_ONCE as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let sent = moves.len();
    let mut threads = Vec::with_capacity(sent);
    for (action_id, message_id, thread_id, payload) in moves {
        let mut payload: serde_json::Value = serde_json::from_str(&payload)?;
        let archive = payload["targetFolderId"].as_i64();
        let instead = |id: i64| if Some(id) == archive { folder } else { id };
        if let Some(payload) = payload.as_object_mut() {
            payload.remove("archiveIn");
            payload.remove("archiveTries");
        }
        payload["targetFolderId"] = folder.into();
        if let Some(targets) = payload["targetFolderIds"].as_array() {
            let targets = targets.iter().filter_map(|id| id.as_i64()).map(instead);
            payload["targetFolderIds"] = targets.collect::<Vec<_>>().into();
        }
        tx.execute(
            "UPDATE pending_actions SET payload = ?2 WHERE id = ?1",
            params![action_id, payload.to_string()],
        )?;
        let Some(message_id) = message_id else {
            continue;
        };
        let filed = repo::messages::filed_in(tx, message_id)?;
        if filed.first().map(|(id, _)| *id) != archive {
            continue;
        }
        repo::messages::set_uid_and_folder(tx, message_id, folder, None)?;
        let linked = repo::accounts::protocol(tx, account_id)?
            .is_some_and(|protocol| protocol.has_multi_mailbox_messages());
        if linked {
            let filed = filed.into_iter().map(|(id, _)| instead(id));
            repo::gmail::set_message_folders(tx, message_id, &filed.collect::<Vec<_>>())?;
        }
        if let Some(thread_id) = thread_id {
            repo::threads::recompute(tx, thread_id)?;
        }
        threads.extend(thread_id);
    }
    threads.sort_unstable();
    threads.dedup();
    Ok((sent, threads))
}

fn change_settings(
    conn: &Connection,
    account_id: i64,
    change: impl FnOnce(&mut AccountSettings),
) -> Result<()> {
    let mut settings = existing_account(conn, account_id)?.settings;
    let before = settings.clone();
    change(&mut settings);
    if settings != before {
        repo::accounts::set_settings(conn, account_id, &settings)?;
    }
    Ok(())
}

fn existing_account(conn: &Connection, account_id: i64) -> Result<AccountConfig> {
    repo::accounts::get_config(conn, account_id)?
        .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
}

/// The folder `names` in the account's Archive, made on the server where it
/// isn't there yet.
async fn folder_for(
    ctx: &SyncCtx,
    config: &AccountConfig,
    server: &mut Server<'_>,
    names: &[String],
) -> Result<i64> {
    let account_id = config.id;
    let mut folder = ctx
        .db
        .read(move |conn| repo::folders::destination(conn, account_id, roles::ARCHIVE))
        .await?
        .ok_or_else(|| CoreError::NotFound("archive folder".into()))?;
    for name in names {
        folder = match child(ctx, &folder, name).await? {
            Some(child) => child,
            None => make(ctx, config, server, &folder, name).await?,
        };
    }
    if takes_mail(&folder) {
        Ok(folder.id)
    } else {
        Err(CoreError::NotAllowed(crate::models::ActionKind::Move))
    }
}

async fn child(ctx: &SyncCtx, parent: &Folder, name: &str) -> Result<Option<Folder>> {
    let (parent, name) = (parent.clone(), name.to_owned());
    ctx.db
        .read(move |conn| repo::folders::child(conn, &parent, &name))
        .await
}

/// Makes the folder `name` in `parent` on the server and here. Another device
/// can have made it since the folders were last listed, and then it's used.
async fn make(
    ctx: &SyncCtx,
    config: &AccountConfig,
    server: &mut Server<'_>,
    parent: &Folder,
    name: &str,
) -> Result<Folder> {
    let (account_id, parent_id) = (parent.account_id, parent.id);
    let made = match server {
        Server::Imap(session) => return make_on_imap(ctx, session, parent, name).await,
        Server::Jmap(client) => {
            let role = jmap_client::mailbox::Role::None;
            let made = client.mailbox_create(name, parent.jmap_id.clone(), role);
            match made.await.map_err(jmap::client::map_error) {
                Ok(mailbox) => {
                    let path = format!("{} / {name}", parent.path);
                    ctx.db
                        .write(move |conn| {
                            let tx = conn.transaction()?;
                            let id =
                                jmap::sync::keep_mailbox(&tx, account_id, &mailbox, &path, None)?;
                            repo::folders::set_parent(&tx, id, Some(parent_id))?;
                            let folder = existing(repo::folders::get(&tx, id)?)?;
                            tx.commit()?;
                            Ok(folder)
                        })
                        .await
                }
                Err(error) => Err(error),
            }
        }
        Server::Exchange(client) => {
            let on_server = ctx
                .db
                .read(move |conn| repo::ews::folder_ews_id(conn, account_id, parent_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("archive folder on the server".into()))?;
            match exchange_actions::make_folder(client, Some(&on_server), name).await {
                Ok(made) => {
                    let path = format!("{}{}{name}", parent.path, repo::ews::DELIMITER);
                    ctx.db
                        .write(move |conn| {
                            let tx = conn.transaction()?;
                            let id = repo::ews::add_folder(
                                &tx,
                                account_id,
                                &made,
                                Some(parent_id),
                                &path,
                            )?;
                            let folder = existing(repo::folders::get(&tx, id)?)?;
                            tx.commit()?;
                            Ok(folder)
                        })
                        .await
                }
                Err(error) => Err(error),
            }
        }
    };
    let error = match made {
        // What the server says of a folder that is there already can be any of
        // these.
        Err(error) if answered(&error) => error,
        made => return made,
    };
    match server {
        Server::Jmap(client) => jmap::sync::sync_mailboxes(ctx, account_id, client).await?,
        Server::Exchange(client) => exchange::refresh_tree(ctx, config, client).await?,
        Server::Imap(_) => {}
    }
    child(ctx, parent, name).await?.ok_or(error)
}

async fn make_on_imap(
    ctx: &SyncCtx,
    session: &mut Session,
    parent: &Folder,
    name: &str,
) -> Result<Folder> {
    let (account_id, parent_id) = (parent.account_id, parent.id);
    let delimiter = parent.delimiter.clone().filter(|it| !it.is_empty());
    let delimiter = delimiter.ok_or_else(|| {
        CoreError::ImapRefused("the archive folder can't have folders in it".into())
    })?;
    let path = format!("{}{delimiter}{name}", parent.path);
    match imap::create_folder(session, &path).await {
        Ok(()) => {}
        Err(CoreError::ImapRefused(reply)) => match imap::select(session, &path).await {
            Ok(_) => {}
            Err(CoreError::ImapRefused(_)) => return Err(CoreError::ImapRefused(reply)),
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    }
    // Clients that show only subscribed folders, this one among them, list it
    // then.
    match imap::subscribe(session, &path).await {
        Err(error)
            if !matches!(error, CoreError::ImapRefused(_))
                && !matches!(waits(&error), Waits::No) =>
        {
            return Err(error);
        }
        Err(error) => tracing::warn!(account_id, %error, "could not subscribe to a new folder"),
        Ok(()) => {}
    }
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let id = repo::folders::upsert(&tx, account_id, &path, Some(&delimiter), None)?;
            repo::folders::set_parent(&tx, id, Some(parent_id))?;
            let folder = existing(repo::folders::get(&tx, id)?)?;
            tx.commit()?;
            Ok(folder)
        })
        .await
}

impl Core {
    pub async fn archive_by(&self, account_id: i64) -> Result<ArchiveChoice> {
        self.db
            .read(move |conn| {
                let settings = existing_account(conn, account_id)?.settings;
                Ok(ArchiveChoice {
                    by: settings.archive_by,
                    refused: settings.archive_refused,
                })
            })
            .await
    }

    pub async fn set_archive_by(&self, account_id: i64, archive_by: ArchiveBy) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                change_settings(&tx, account_id, |settings| {
                    settings.archive_by = archive_by;
                    settings.archived_by_date |= archive_by != ArchiveBy::OneFolder;
                    settings.archive_refused = None;
                })?;
                let settings = existing_account(&tx, account_id)?.settings;
                tx.commit()?;
                Ok(settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        // The Archive lists the mail in these folders from now on.
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }
}

#[cfg(test)]
#[path = "archive_by_date_tests.rs"]
mod tests;
