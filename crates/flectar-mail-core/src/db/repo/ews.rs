//! What the sync of an Exchange account keeps (#809): the server's folder
//! tree, where each folder's changes were read up to, and which messages a
//! folder's listing has met. Graph and EWS use the same schema and offline
//! operations. The historical `ews_` columns store opaque remote identifiers
//! and cursors scoped to an account whose transport never changes.

use crate::error::Result;
use crate::models::now_ms;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

/// The separator of the paths of an Exchange account's folders, which are
/// made of the names of the folders they're in, as JMAP's are.
pub const DELIMITER: &str = " / ";

/// A folder of the server's tree under the root of the folders the user
/// sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFolder {
    pub ews_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub mail: bool,
    pub hidden: bool,
}

/// Where the folder tree's changes were read up to.
pub fn folder_state(conn: &Connection, account_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT folder_state FROM ews_sync_state WHERE account_id = ?1",
            params![account_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

pub fn set_folder_state(conn: &Connection, account_id: i64, state: Option<&str>) -> Result<()> {
    conn.execute(
        "INSERT INTO ews_sync_state (account_id, folder_state) VALUES (?1, ?2)
         ON CONFLICT(account_id) DO UPDATE SET folder_state = excluded.folder_state",
        params![account_id, state],
    )?;
    Ok(())
}

/// The server's folder tree as the last sync left it.
pub fn tree(conn: &Connection, account_id: i64) -> Result<Vec<TreeFolder>> {
    let mut stmt = conn.prepare(
        "SELECT ews_id, parent_id, name, mail, hidden FROM ews_folders
         WHERE account_id = ?1 ORDER BY ews_id",
    )?;
    Ok(stmt
        .query_map(params![account_id], |row| {
            Ok(TreeFolder {
                ews_id: row.get(0)?,
                parent_id: row.get(1)?,
                name: row.get(2)?,
                mail: row.get(3)?,
                hidden: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Keeps the folder tree's changes: `changed` folders as they are now and
/// the `deleted` ones gone. `whole` replaces the tree with `changed`, as a
/// listing of every folder does.
pub fn change_tree(
    conn: &Connection,
    account_id: i64,
    changed: &[TreeFolder],
    deleted: &[String],
    whole: bool,
) -> Result<()> {
    if whole {
        conn.execute(
            "DELETE FROM ews_folders WHERE account_id = ?1",
            params![account_id],
        )?;
    }
    let mut put = conn.prepare(
        "INSERT INTO ews_folders (account_id, ews_id, parent_id, name, mail, hidden)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account_id, ews_id) DO UPDATE SET parent_id = excluded.parent_id,
           name = excluded.name, mail = excluded.mail, hidden = excluded.hidden",
    )?;
    for folder in changed {
        put.execute(params![
            account_id,
            folder.ews_id,
            folder.parent_id,
            folder.name,
            folder.mail,
            folder.hidden
        ])?;
    }
    let mut delete =
        conn.prepare("DELETE FROM ews_folders WHERE account_id = ?1 AND ews_id = ?2")?;
    for ews_id in deleted {
        delete.execute(params![account_id, ews_id])?;
    }
    Ok(())
}

/// A folder of the account, as the server's tree places it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedFolder {
    pub ews_id: String,
    pub path: String,
    pub role: Option<&'static str>,
    /// The id of the folder it's in, unless it's at the top.
    pub parent_id: Option<String>,
}

/// What removing mail changed: the threads it was in, and the files of its
/// stored messages.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Removed {
    pub thread_ids: Vec<i64>,
    pub paths: Vec<String>,
}

impl Removed {
    fn thread(&mut self, thread_id: Option<i64>) {
        if let Some(thread_id) = thread_id
            && !self.thread_ids.contains(&thread_id)
        {
            self.thread_ids.push(thread_id);
        }
    }

    pub fn extend(&mut self, other: Removed) {
        for thread_id in other.thread_ids {
            self.thread(Some(thread_id));
        }
        self.paths.extend(other.paths);
    }
}

/// Makes the account's folders those of `placed`, which lists parents
/// before the folders in them. Each keeps its row, found by its id; a new
/// one takes over the account's folder with no id for the same purpose,
/// such as the Drafts that a draft saved before the first sync made, or
/// at the same path. The folders no longer placed go with the server's mail
/// in them, and mail only this device has in folders not on the server
/// moves to the folder for its purpose. Returns what that removed and the
/// threads of mail that moved; threads are recomputed.
pub fn place_folders(
    conn: &Connection,
    account_id: i64,
    placed: &[PlacedFolder],
) -> Result<(Removed, Vec<i64>)> {
    let favorites = super::favorite_folders::of_account(conn, account_id)?;
    let wanted = placed
        .iter()
        .map(|folder| folder.ews_id.as_str())
        .collect::<HashSet<_>>();
    let mut removed = Removed::default();
    // First the folders that go, whose paths others may take.
    let current = conn
        .prepare(
            "SELECT id, ews_id, path FROM folders WHERE account_id = ?1 AND ews_id IS NOT NULL",
        )?
        .query_map(params![account_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut previous = HashMap::new();
    let mut gone = HashSet::new();
    for (folder_id, ews_id, path) in current {
        if wanted.contains(ews_id.as_str()) {
            previous.insert(ews_id, (folder_id, path));
        } else {
            gone.insert(path);
            removed.extend(remove_folder(conn, folder_id)?);
        }
    }
    super::folders::forget_choices(conn, account_id, &gone)?;
    // Paths are given out anew, so folders that swapped names don't meet.
    conn.execute(
        "UPDATE folders SET path = char(1) || id WHERE account_id = ?1 AND ews_id IS NOT NULL",
        params![account_id],
    )?;
    let mut local_ids: HashMap<&str, i64> = HashMap::with_capacity(placed.len());
    let mut renamed = HashMap::new();
    for folder in placed {
        let kept = previous.remove(&folder.ews_id);
        let row = match &kept {
            Some((id, _)) => Some(*id),
            None => adoptable(conn, account_id, folder)?,
        };
        let path = free_path(conn, account_id, &folder.path, &folder.ews_id, row)?;
        if let Some((_, old)) = kept
            && old != path
        {
            renamed.insert(old, path.clone());
        }
        // Folders go in any, but those with a purpose keep their names
        // and stay, as the server's well-known folders do. The Archive is
        // a folder of the user's, known by its name.
        let own = folder
            .role
            .is_none_or(|role| role == crate::models::roles::ARCHIVE);
        let folder_id = match row {
            Some(folder_id) => {
                conn.execute(
                    "UPDATE folders SET path = ?2, delimiter = ?3, role = ?4, detected_role = ?4,
                       ews_id = ?5, selectable = 1, missing_on_server = 0, backfill_done = 1,
                       can_create_children = 1, can_rename = ?6, can_delete = ?6,
                       can_add_mail = 1, can_remove_mail = 1, can_mark_read = 1,
                       can_set_keywords = 1
                     WHERE id = ?1",
                    params![folder_id, path, DELIMITER, folder.role, folder.ews_id, own],
                )?;
                folder_id
            }
            None => {
                conn.execute(
                    "INSERT INTO folders (account_id, path, delimiter, role, detected_role,
                                          ews_id, backfill_done, can_create_children,
                                          can_rename, can_delete)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5, 1, 1, ?6, ?6)",
                    params![account_id, path, DELIMITER, folder.role, folder.ews_id, own],
                )?;
                conn.last_insert_rowid()
            }
        };
        let parent = folder
            .parent_id
            .as_deref()
            .and_then(|parent| local_ids.get(parent))
            .copied();
        super::folders::set_parent(conn, folder_id, parent)?;
        local_ids.insert(&folder.ews_id, folder_id);
    }
    // Then mail only this device has outside the server's folders, which a
    // folder no longer there may have left too.
    let moved = super::messages::rehome_mail(conn, account_id, "f.ews_id IS NULL")?;
    conn.execute(
        "DELETE FROM folders WHERE account_id = ?1 AND ews_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.folder_id = folders.id)",
        params![account_id],
    )?;
    for thread_id in removed.thread_ids.iter().chain(&moved) {
        super::threads::recompute(conn, *thread_id)?;
    }
    if !renamed.is_empty() {
        super::folders::follow_choices(conn, account_id, |old| renamed.get(old).cloned())?;
    }
    super::favorite_folders::follow(conn, account_id, &favorites)?;
    Ok((removed, moved))
}

/// Keeps the folder `folder` the server just made at `path`, in the
/// account's folder `parent` or at the top, until its tree's next changes
/// place it. Its mail syncs from the next pass. Returns its id.
pub fn add_folder(
    conn: &Connection,
    account_id: i64,
    folder: &TreeFolder,
    parent: Option<i64>,
    path: &str,
) -> Result<i64> {
    change_tree(conn, account_id, std::slice::from_ref(folder), &[], false)?;
    // A sync that ran since may have placed it.
    if let Some(folder_id) = by_ews_id(conn, account_id, &folder.ews_id)? {
        return Ok(folder_id);
    }
    let path = free_path(conn, account_id, path, &folder.ews_id, None)?;
    conn.execute(
        "INSERT INTO folders (account_id, path, delimiter, ews_id, backfill_done,
                              can_create_children, can_rename, can_delete)
         VALUES (?1, ?2, ?3, ?4, 1, 1, 1, 1)",
        params![account_id, path, DELIMITER, folder.ews_id],
    )?;
    let folder_id = conn.last_insert_rowid();
    super::folders::set_parent(conn, folder_id, parent)?;
    Ok(folder_id)
}

/// Names the folder `ews_id` of the server's tree `name`, as it was
/// renamed from here, until its tree's next changes say so.
pub fn rename_in_tree(conn: &Connection, account_id: i64, ews_id: &str, name: &str) -> Result<()> {
    conn.execute(
        "UPDATE ews_folders SET name = ?3 WHERE account_id = ?1 AND ews_id = ?2",
        params![account_id, ews_id, name],
    )?;
    Ok(())
}

/// The account's folder with this id on the server, by its id here.
pub fn by_ews_id(conn: &Connection, account_id: i64, ews_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM folders WHERE account_id = ?1 AND ews_id = ?2",
            params![account_id, ews_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// The folder of the account, not on the server, that the new server
/// folder `folder` takes over: the one for its purpose, else the one at its
/// path.
fn adoptable(conn: &Connection, account_id: i64, folder: &PlacedFolder) -> Result<Option<i64>> {
    if let Some(role) = folder.role
        && let Some(id) = conn
            .query_row(
                "SELECT id FROM folders WHERE account_id = ?1 AND ews_id IS NULL
                   AND (role = ?2 OR detected_role = ?2) AND missing_on_server = 0
                 ORDER BY id LIMIT 1",
                params![account_id, role],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
    {
        return Ok(Some(id));
    }
    Ok(conn
        .query_row(
            "SELECT id FROM folders WHERE account_id = ?1 AND ews_id IS NULL AND path = ?2",
            params![account_id, folder.path],
            |row| row.get(0),
        )
        .optional()?)
}

/// `path`, or, when another folder of the account has it, `path` with the
/// end of `ews_id` after it. `row` is the folder's own row, if it has one.
pub(super) fn free_path(
    conn: &Connection,
    account_id: i64,
    path: &str,
    ews_id: &str,
    row: Option<i64>,
) -> Result<String> {
    let taken = |candidate: &str| -> Result<bool> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM folders WHERE account_id = ?1 AND path = ?2 AND id IS NOT ?3",
                params![account_id, candidate, row],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    };
    if !taken(path)? {
        return Ok(path.to_owned());
    }
    // Folder ids of one mailbox share their start, and differ at the end.
    let mut tail = ews_id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>();
    tail.reverse();
    let tail = tail.into_iter().collect::<String>();
    let mut candidate = format!("{path} [{tail}]");
    let mut suffix = 2;
    while taken(&candidate)? {
        candidate = format!("{path} [{tail}] {suffix}");
        suffix += 1;
    }
    Ok(candidate)
}

/// Removes a folder that is no longer on the server, or no longer synced,
/// with the mail the server had in it. Work queued for that mail can't be
/// done anymore, but sends, whose messages are the account's own. Mail only
/// this device has keeps the folder until it moves to the folder for its
/// purpose.
fn remove_folder(conn: &Connection, folder_id: i64) -> Result<Removed> {
    super::actions::end_empty_trash_for_lost_folder(conn, folder_id)?;
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2,
           last_error = 'the folder is no longer on the server'
         WHERE state IN ('pending', 'inflight')
           AND kind NOT IN ('send', 'append_sent')
           AND message_id IN (SELECT id FROM messages WHERE folder_id = ?1)",
        params![folder_id, now_ms()],
    )?;
    let rows = conn
        .prepare(
            "SELECT id, thread_id, raw_path FROM messages
             WHERE folder_id = ?1 AND ews_id IS NOT NULL",
        )?
        .query_map(params![folder_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut removed = Removed::default();
    for (id, thread_id, path) in rows {
        if detach_edited_draft(conn, id)? {
            continue;
        }
        removed.thread(thread_id);
        removed.paths.extend(path);
        super::messages::delete(conn, id)?;
    }
    conn.execute(
        "DELETE FROM sync_failures WHERE folder_id = ?1",
        params![folder_id],
    )?;
    let kept: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE folder_id = ?1)",
        params![folder_id],
        |row| row.get(0),
    )?;
    if kept {
        conn.execute(
            "UPDATE folders SET ews_id = NULL, ews_item_state = NULL, ews_listing = 0,
               ews_history_from = NULL, missing_on_server = 1, server_messages = NULL,
               server_unseen = NULL, server_only_unseen = NULL
             WHERE id = ?1",
            params![folder_id],
        )?;
    } else {
        conn.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
    }
    Ok(removed)
}

/// A folder of the account as its sync reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFolder {
    pub id: i64,
    pub ews_id: String,
    pub path: String,
    pub role: Option<String>,
    /// Where its item changes were read up to.
    pub item_state: Option<String>,
    /// Whether a listing of every item in it runs.
    pub listing: bool,
    /// The receipt time from which its listing downloaded mail, `None` for
    /// all of it.
    pub history_from: Option<i64>,
}

impl SyncedFolder {
    /// Whether mail received at `received_ms` that is in the folder on the
    /// server but not here is still to come as new mail, to a sync that
    /// started at `live_since`. A finished listing has met all that was there
    /// from `history_from` on, so the folder's next changes bring it. While a
    /// listing runs, only what came in since the sync started is sure to be
    /// new. Other mail not here is history.
    pub fn awaits(&self, received_ms: Option<i64>, live_since: i64) -> bool {
        if self.item_state.is_none() {
            return false;
        }
        if self.listing {
            return received_ms.is_some_and(|received| received >= live_since);
        }
        self.history_from
            .zip(received_ms)
            .is_none_or(|(from, received)| received >= from)
    }
}

/// When the newest message of a folder that its listing or its changes named
/// was received.
pub fn newest_named(conn: &Connection, folder_id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MAX(COALESCE(internal_date, date)) FROM messages
         WHERE folder_id = ?1 AND ews_id IS NOT NULL AND ews_unlisted = 0",
        params![folder_id],
        |row| row.get(0),
    )?)
}

/// The account's folders on the server: the Inbox first, then the folders
/// with a purpose, then the rest by path.
pub fn synced_folders(conn: &Connection, account_id: i64) -> Result<Vec<SyncedFolder>> {
    let mut stmt = conn.prepare(
        "SELECT id, ews_id, path, role, ews_item_state, ews_listing, ews_history_from
         FROM folders WHERE account_id = ?1 AND ews_id IS NOT NULL
         ORDER BY role IS NOT 'inbox', role IS NULL, path",
    )?;
    Ok(stmt
        .query_map(params![account_id], |row| {
            Ok(SyncedFolder {
                id: row.get(0)?,
                ews_id: row.get(1)?,
                path: row.get(2)?,
                role: row.get(3)?,
                item_state: row.get(4)?,
                listing: row.get(5)?,
                history_from: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Starts a listing of every item in a folder, which downloads the mail
/// received from `history_from` on, or all of it: the mail kept of it waits
/// to be met.
pub fn begin_listing(conn: &Connection, folder_id: i64, history_from: Option<i64>) -> Result<()> {
    conn.execute(
        "UPDATE folders SET ews_item_state = NULL, ews_listing = 1, ews_history_from = ?2
         WHERE id = ?1",
        params![folder_id, history_from],
    )?;
    conn.execute(
        "UPDATE messages SET ews_unlisted = 1 WHERE folder_id = ?1 AND ews_id IS NOT NULL",
        params![folder_id],
    )?;
    Ok(())
}

/// Keeps that a folder's running listing downloads only the mail received
/// from `history_from` on, as its later pages do once the mail history is
/// shorter, so a longer history lists the folder again.
pub fn narrow_listing(conn: &Connection, folder_id: i64, history_from: Option<i64>) -> Result<()> {
    conn.execute(
        "UPDATE folders SET ews_history_from = ?2 WHERE id = ?1 AND ews_listing = 1",
        params![folder_id, history_from],
    )?;
    Ok(())
}

/// Whether the sync of `folder` can go on from where it was: its listing can
/// have started over meanwhile, which then goes first.
pub fn goes_on(conn: &Connection, folder: &SyncedFolder) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM folders
                        WHERE id = ?1 AND ews_item_state IS ?2 AND ews_listing = ?3)",
        params![folder.id, folder.item_state, folder.listing],
        |row| row.get(0),
    )?)
}

pub fn set_item_state(conn: &Connection, folder_id: i64, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE folders SET ews_item_state = ?2 WHERE id = ?1",
        params![folder_id, state],
    )?;
    Ok(())
}

/// Ends a folder's listing: the mail it didn't meet is no longer there, but
/// what has work queued, which waits for it. Returns what that removed;
/// threads are recomputed.
pub fn finish_listing(conn: &Connection, folder_id: i64) -> Result<Removed> {
    let rows = conn
        .prepare(
            "SELECT id, thread_id, raw_path FROM messages
             WHERE folder_id = ?1 AND ews_unlisted = 1",
        )?
        .query_map(params![folder_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut removed = Removed::default();
    for (id, thread_id, path) in rows {
        if super::actions::has_pending_for_message(conn, id)? || detach_edited_draft(conn, id)? {
            continue;
        }
        removed.thread(thread_id);
        removed.paths.extend(path);
        super::messages::delete(conn, id)?;
    }
    conn.execute(
        "UPDATE messages SET ews_unlisted = 0 WHERE folder_id = ?1 AND ews_unlisted = 1",
        params![folder_id],
    )?;
    conn.execute(
        "UPDATE folders SET ews_listing = 0 WHERE id = ?1",
        params![folder_id],
    )?;
    for thread_id in &removed.thread_ids {
        super::threads::recompute(conn, *thread_id)?;
    }
    Ok(removed)
}

/// Ends a folder's listing, but leaves the mail that it didn't meet for
/// [`unlisted`]: some of it came in while the listing ran.
pub fn end_listing(conn: &Connection, folder_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE folders SET ews_listing = 0 WHERE id = ?1",
        params![folder_id],
    )?;
    Ok(())
}

/// At most `most` messages of a folder that no listing and no change named yet,
/// with their ids on the server: those whose id here is above `past`, and with
/// `after`, only the ones received later. What has work queued waits for it.
pub fn unlisted(
    conn: &Connection,
    folder_id: i64,
    past: i64,
    after: Option<i64>,
    most: usize,
) -> Result<Vec<(i64, String)>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, ews_id FROM messages m
             WHERE folder_id = ?1 AND ews_unlisted = 1 AND ews_id IS NOT NULL AND id > ?2
               AND (?3 IS NULL OR COALESCE(internal_date, date) > ?3)
               AND NOT EXISTS (SELECT 1 FROM pending_actions a
                               WHERE a.message_id = m.id AND a.state IN ('pending', 'inflight'))
             ORDER BY id LIMIT ?4",
        )?
        .query_map(params![folder_id, past, after, most as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Notes whether the message `id` still waits for a listing or a change to
/// name it.
pub fn set_unlisted(conn: &Connection, id: i64, unlisted: bool) -> Result<()> {
    conn.prepare_cached("UPDATE messages SET ews_unlisted = ?2 WHERE id = ?1")?
        .execute(params![id, unlisted])?;
    Ok(())
}

pub fn is_unlisted(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT ews_unlisted FROM messages WHERE id = ?1")?
        .query_row(params![id], |row| row.get(0))?)
}

/// A message of the account kept here, by its id on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptMessage {
    pub id: i64,
    pub folder_id: Option<i64>,
    pub thread_id: Option<i64>,
    pub raw_path: Option<String>,
    pub subject: String,
    /// The subject is from the message's own text, so it can differ from the
    /// server's.
    pub own_subject: bool,
    pub is_read: bool,
    pub is_starred: bool,
    pub is_draft: bool,
    /// The version the server gave the draft. One that came over Exchange Web
    /// Services in an earlier version of the app has none.
    pub graph_draft_key: Option<String>,
    /// It is a draft written on this device.
    pub edited_here: bool,
    pub has_attachments: bool,
    /// What the server said the message takes, attachments included.
    pub size: Option<i64>,
}

pub fn message(conn: &Connection, account_id: i64, ews_id: &str) -> Result<Option<KeptMessage>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, folder_id, thread_id, raw_path, subject, is_read, is_starred, is_draft,
                    has_attachments, size, graph_draft_key,
                    is_draft = 1 AND EXISTS (SELECT 1 FROM drafts_meta d
                                             WHERE d.message_id = messages.id),
                    EXISTS (SELECT 1 FROM text_readings t
                            WHERE t.message_id = messages.id AND t.own_header = 1)
             FROM messages WHERE account_id = ?1 AND ews_id = ?2",
        )?
        .query_row(params![account_id, ews_id], |row| {
            Ok(KeptMessage {
                id: row.get(0)?,
                folder_id: row.get(1)?,
                thread_id: row.get(2)?,
                raw_path: row.get(3)?,
                subject: row.get(4)?,
                is_read: row.get(5)?,
                is_starred: row.get(6)?,
                is_draft: row.get(7)?,
                has_attachments: row.get(8)?,
                size: row.get(9)?,
                graph_draft_key: row.get(10)?,
                edited_here: row.get(11)?,
                own_subject: row.get(12)?,
            })
        })
        .optional()?)
}

/// Gives a new message its id on the server.
pub fn set_message_id(conn: &Connection, id: i64, ews_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE messages SET ews_id = ?2, ews_unlisted = 0 WHERE id = ?1",
        params![id, ews_id],
    )?;
    Ok(())
}

/// The message is in `folder_id` on the server, read or not and flagged or
/// not as it says, and its folder's listing met it. Work queued on it keeps
/// what it changes, as that is still on its way to the server. A message read
/// only here stays read. Returns whether that changed what shows.
pub fn keep_message(
    conn: &Connection,
    message: &KeptMessage,
    folder_id: i64,
    is_read: bool,
    is_starred: bool,
) -> Result<bool> {
    let pending = super::actions::has_pending_for_message(conn, message.id)?;
    let mut is_read = is_read;
    if is_read {
        forget_read_only_here(conn, message.id)?;
    } else if message.is_read {
        is_read = is_read_only_here(conn, message.id)?;
    }
    let (folder_id, is_read, is_starred) = if pending {
        (message.folder_id, message.is_read, message.is_starred)
    } else {
        (Some(folder_id), is_read, is_starred)
    };
    conn.execute(
        "UPDATE messages SET folder_id = ?2, is_read = ?3, is_starred = ?4, ews_unlisted = 0
         WHERE id = ?1",
        params![message.id, folder_id, is_read, is_starred],
    )?;
    Ok(folder_id != message.folder_id
        || is_read != message.is_read
        || is_starred != message.is_starred)
}

/// Notes the version that the draft `id` has on the server once a change from
/// here is made there.
pub fn set_draft_version(conn: &Connection, id: i64, version: &str) -> Result<()> {
    conn.execute(
        "UPDATE messages SET graph_draft_key = ?2
         WHERE id = ?1 AND is_draft = 1 AND ews_id IS NOT NULL",
        params![id, version],
    )?;
    Ok(())
}

/// Notes that the message is read here and stays unread on the server, unless
/// it was marked unread here since. Marking it unread later leaves the note
/// until the server has that, as it can be taken back.
pub fn note_read_only_here(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO read_only_here (message_id)
         SELECT id FROM messages WHERE id = ?1 AND is_read = 1",
    )?
    .execute([id])?;
    Ok(())
}

fn is_read_only_here(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM read_only_here WHERE message_id = ?1)")?
        .query_row([id], |row| row.get(0))?)
}

/// The message is read or unread on the server as it is here.
pub fn forget_read_only_here(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM read_only_here WHERE message_id = ?1")?
        .execute([id])?;
    Ok(())
}

/// The message was marked read or unread on the server. Returns whether
/// that changed it here.
pub fn set_read(conn: &Connection, message: &KeptMessage, is_read: bool) -> Result<bool> {
    if message.is_read == is_read || super::actions::has_pending_for_message(conn, message.id)? {
        return Ok(false);
    }
    conn.execute(
        "UPDATE messages SET is_read = ?2 WHERE id = ?1",
        params![message.id, is_read],
    )?;
    Ok(true)
}

/// A server draft edited on this device has a drafts_meta row. If Outlook
/// changes or deletes its copy, leave the user's work as a local draft, unless
/// it was thrown away.
fn detach_edited_draft(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "UPDATE messages SET ews_id = NULL, graph_draft_key = NULL, ews_unlisted = 0
         WHERE id = ?1 AND is_draft = 1 AND ews_id IS NOT NULL
           AND EXISTS (SELECT 1 FROM drafts_meta WHERE message_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM folders f
                           WHERE f.id = messages.folder_id AND f.role = 'trash')",
        )?
        .execute([id])?
        == 1)
}

/// The draft `id` stood for the copy in Sent of what it was when it went out,
/// and is another message now. The copy comes as one of its own with the next
/// listing of Sent.
pub fn leave_copy(conn: &Connection, id: i64) -> Result<()> {
    let account_id: Option<i64> = conn
        .query_row(
            "UPDATE messages SET ews_id = NULL, ews_unlisted = 0
             WHERE id = ?1 AND is_draft = 1 AND ews_id IS NOT NULL
             RETURNING account_id",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(account_id) = account_id else {
        return Ok(());
    };
    match super::folders::by_role(conn, account_id, crate::models::roles::SENT)? {
        Some(sent) => list_again(conn, sent.id),
        None => Ok(()),
    }
}

/// Removes a message that is no longer on the server, unless work queued on
/// it waits. Returns what that removed; its thread is the caller's to
/// recompute.
pub fn remove_message(conn: &Connection, message: &KeptMessage) -> Result<Removed> {
    let mut removed = Removed::default();
    if super::actions::has_pending_for_message(conn, message.id)?
        || detach_edited_draft(conn, message.id)?
    {
        return Ok(removed);
    }
    removed.thread(message.thread_id);
    removed.paths.extend(message.raw_path.clone());
    super::messages::delete(conn, message.id)?;
    Ok(removed)
}

/// What a queued change needs to know of a message: the id the server has
/// it under, and, for mail this device sent, its Message-ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerMessage {
    pub account_id: i64,
    pub ews_id: Option<String>,
    pub is_outgoing: bool,
    pub message_id: Option<String>,
}

pub fn server_message(conn: &Connection, id: i64) -> Result<Option<ServerMessage>> {
    Ok(conn
        .prepare_cached(
            "SELECT account_id, ews_id, is_outgoing, message_id FROM messages WHERE id = ?1",
        )?
        .query_row(params![id], |row| {
            Ok(ServerMessage {
                account_id: row.get(0)?,
                ews_id: row.get(1)?,
                is_outgoing: row.get(2)?,
                message_id: row.get(3)?,
            })
        })
        .optional()?)
}

/// Gives mail this device sent the id of its copy on the server, unless
/// another message here has that copy already. Returns whether it did.
pub fn adopt(conn: &Connection, account_id: i64, id: i64, ews_id: &str) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE messages SET ews_id = ?3, ews_unlisted = 0
         WHERE id = ?1 AND account_id = ?2 AND ews_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM messages WHERE account_id = ?2 AND ews_id = ?3)",
        params![id, account_id, ews_id],
    )? == 1)
}

/// The message of the account this device sent that the server's copy
/// `message_id` in Sent Items, `sent_folder`, is a copy of: one in Sent
/// whose copy wasn't met yet, as the server has it, or a draft on its way
/// out. None when there is no such message, or more than one.
pub fn sent_original(
    conn: &Connection,
    account_id: i64,
    sent_folder: i64,
    message_id: &str,
) -> Result<Option<i64>> {
    if message_id.is_empty() {
        return Ok(None);
    }
    let ids = conn
        .prepare_cached(
            "SELECT id FROM messages m
             WHERE account_id = ?1 AND message_id = ?3 AND raw_path IS NOT NULL
               AND ((ews_id IS NULL AND is_outgoing = 1
                     AND (folder_id = ?2 OR EXISTS (
                       SELECT 1 FROM pending_actions a
                       WHERE a.message_id = m.id AND a.state IN ('pending', 'inflight')
                         AND a.kind IN ('archive','unarchive','trash','spam','not_spam','move')
                         AND json_extract(a.payload, '$.srcFolderId') = ?2)))
                    OR (is_draft = 1 AND EXISTS (
                       SELECT 1 FROM pending_actions a
                       WHERE a.message_id = m.id AND a.kind = 'send' AND a.state = 'inflight')))
             ORDER BY id LIMIT 2",
        )?
        .query_map(params![account_id, sent_folder, message_id], |row| {
            row.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(match ids.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

/// Whether a queued deletion waits for the server's item `ews_id`, as the
/// copy in Drafts of a draft this device sent: the item isn't new mail.
pub fn deletion_queued(conn: &Connection, account_id: i64, ews_id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM pending_actions
               WHERE account_id = ?1 AND kind = 'delete_permanently'
                 AND state IN ('pending', 'inflight')
                 AND json_extract(payload, '$.ewsId') = ?2)",
        )?
        .query_row(params![account_id, ews_id], |row| row.get(0))?)
}

/// A temporary Graph draft being assembled by the submission worker.
pub fn uploading_draft(conn: &Connection, account_id: i64, id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM pending_actions
         WHERE account_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')
           AND json_extract(payload, '$.graphDraftId') = ?2)",
        )?
        .query_row(params![account_id, id], |row| row.get(0))?)
}

/// The folder the server has a message in: the one a queued move takes it
/// from, while the move waits, or the one it shows in here.
pub fn server_folder(conn: &Connection, message: &KeptMessage) -> Result<Option<i64>> {
    let source: Option<i64> = conn
        .prepare_cached(
            "SELECT json_extract(payload, '$.srcFolderId') FROM pending_actions
             WHERE message_id = ?1 AND state IN ('pending', 'inflight')
               AND kind IN ('archive','unarchive','trash','spam','not_spam','move')
             ORDER BY id LIMIT 1",
        )?
        .query_row(params![message.id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(source.or(message.folder_id))
}

/// The id on the server of the account's folder `folder_id`.
pub fn folder_ews_id(conn: &Connection, account_id: i64, folder_id: i64) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT ews_id FROM folders WHERE id = ?1 AND account_id = ?2")?
        .query_row(params![folder_id, account_id], |row| {
            row.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten())
}

/// A queued Graph deletion can only act in its original folder. Ordinary
/// permanent deletes are limited to Trash and Junk. Removing the source
/// after a confirmed cross-account transfer can start in any folder.
pub fn graph_delete_source(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    folder_id: i64,
    transferred: bool,
) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT f.ews_id FROM messages m JOIN folders f ON m.folder_id = f.id
             WHERE m.account_id = ?1 AND f.account_id = ?1 AND m.id = ?2 AND f.id = ?3
               AND f.ews_id IS NOT NULL AND (?4 OR f.role IN ('trash', 'spam'))",
        )?
        .query_row(
            params![account_id, message_id, folder_id, transferred],
            |row| row.get(0),
        )
        .optional()?)
}

/// A pending delete may have kept a previous delta from applying a move.
/// Preserve the local row and cached MIME, and respect any newer local move.
pub fn reconcile_graph_move(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    source: i64,
    remote_id: &str,
    destination: &str,
) -> Result<Option<i64>> {
    let Some(target) = by_ews_id(conn, account_id, destination)? else {
        // A newly created folder will arrive with its own listing.
        return Ok(None);
    };
    if super::actions::has_active_move_from(conn, message_id, source)? {
        return Ok(None);
    }
    let thread = conn
        .query_row(
            "UPDATE messages SET folder_id = ?1, ews_unlisted = 0
         WHERE account_id = ?2 AND id = ?3 AND folder_id = ?4 AND ews_id = ?5
         RETURNING thread_id",
            params![target, account_id, message_id, source, remote_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten();
    if let Some(id) = thread {
        super::threads::recompute(conn, id)?;
    }
    Ok(thread)
}

/// Forgets that the server has the message `id`: it's gone from there
/// under the id it was known by, as another device deleted it or moved it
/// where its folder's sync finds it. Work queued on it can't be done
/// anymore, but a send, whose message goes out as it is here: that message
/// stays, without the id. Returns what that removed; its thread is the
/// caller's to recompute.
pub fn forget(conn: &Connection, id: i64) -> Result<Removed> {
    let mut removed = Removed::default();
    if detach_edited_draft(conn, id)? {
        return Ok(removed);
    }
    let Some((thread_id, raw_path)) = conn
        .query_row(
            "SELECT thread_id, raw_path FROM messages WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(removed);
    };
    let sending: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight'))",
        params![id],
        |row| row.get(0),
    )?;
    if sending {
        conn.execute(
            "UPDATE messages SET ews_id = NULL, ews_unlisted = 0 WHERE id = ?1",
            params![id],
        )?;
        return Ok(removed);
    }
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2,
           last_error = 'the message is no longer on the server'
         WHERE message_id = ?1 AND state = 'pending' AND kind NOT IN ('send', 'append_sent')",
        params![id, now_ms()],
    )?;
    removed.thread(thread_id);
    removed.paths.extend(raw_path);
    super::messages::delete(conn, id)?;
    Ok(removed)
}

/// The message `id` moved on the server from its item `old` to `new`, the
/// id the server gave the moved item. Without one, or with one another
/// message here has, it's forgotten, and its new folder's sync finds it.
/// Returns what that removed; threads are the caller's to recompute.
pub fn moved(
    conn: &Connection,
    account_id: i64,
    id: i64,
    old: &str,
    new: Option<&str>,
) -> Result<Removed> {
    if let Some(new) = new {
        let changed = conn.execute(
            "UPDATE messages SET ews_id = ?4, ews_unlisted = 0
             WHERE id = ?1 AND account_id = ?2 AND ews_id = ?3
               AND NOT EXISTS (SELECT 1 FROM messages
                               WHERE account_id = ?2 AND ews_id = ?4 AND id != ?1)",
            params![id, account_id, old, new],
        )?;
        if changed == 1 {
            return Ok(Removed::default());
        }
    }
    forget(conn, id)
}

/// What tells the message `id` from others on the server, wherever it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub message_id: String,
    pub from: String,
    pub subject: String,
    /// In milliseconds.
    pub date: i64,
}

/// See [`Identity`]. None for a message without a Message-ID.
pub fn identity(conn: &Connection, id: i64) -> Result<Option<Identity>> {
    Ok(conn
        .prepare_cached(
            "SELECT message_id, COALESCE(from_addr, ''), subject, date FROM messages
             WHERE id = ?1 AND COALESCE(message_id, '') <> ''",
        )?
        .query_row(params![id], |row| {
            Ok(Identity {
                message_id: row.get(0)?,
                from: row.get(1)?,
                subject: row.get(2)?,
                date: row.get(3)?,
            })
        })
        .optional()?)
}

/// The server has the message `id` as its item `new` now, which a move made
/// whose answer never came. A sync may have found that item before, as mail
/// new here. The message that was here all along takes its place, as Undo
/// knows that one. Returns what that removed; threads are the caller's to
/// recompute.
pub fn found_again(conn: &Connection, account_id: i64, id: i64, new: &str) -> Result<Removed> {
    let mut removed = Removed::default();
    if let Some(other) = message(conn, account_id, new)?.filter(|other| other.id != id) {
        removed = forget(conn, other.id)?;
    }
    set_message_id(conn, id, new)?;
    Ok(removed)
}

/// Lists the folder `folder_id` again with its next sync, which then shows
/// what is in it.
pub fn list_again(conn: &Connection, folder_id: i64) -> Result<()> {
    let history_from: Option<Option<i64>> = conn
        .query_row(
            "SELECT ews_history_from FROM folders WHERE id = ?1 AND ews_id IS NOT NULL",
            params![folder_id],
            |row| row.get(0),
        )
        .optional()?;
    match history_from {
        Some(history_from) => begin_listing(conn, folder_id, history_from),
        None => Ok(()),
    }
}

/// Which of the server's ids `ids` the account's messages here have.
pub fn known_ids(conn: &Connection, account_id: i64, ids: &[String]) -> Result<HashSet<String>> {
    let mut stmt =
        conn.prepare_cached("SELECT 1 FROM messages WHERE account_id = ?1 AND ews_id = ?2")?;
    let mut known = HashSet::new();
    for id in ids {
        if stmt
            .query_row(params![account_id, id], |_| Ok(()))
            .optional()?
            .is_some()
        {
            known.insert(id.clone());
        }
    }
    Ok(known)
}

/// Those of `ids` that a listing of the folder or a change to it named already.
pub fn met_ids(conn: &Connection, folder_id: i64, ids: &[String]) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT 1 FROM messages WHERE folder_id = ?1 AND ews_id = ?2 AND ews_unlisted = 0",
    )?;
    let mut met = HashSet::new();
    for id in ids {
        if stmt.exists(params![folder_id, id])? {
            met.insert(id.clone());
        }
    }
    Ok(met)
}

/// An Exchange message whose body downloads ahead of time (#253).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedBody {
    pub message_id: i64,
    pub size: i64,
}

/// Repeats the WHERE terms of `idx_messages_ews_pending_body`, so the queue
/// is read from that index. `?6` picks the Inbox's messages, or everything
/// else but Spam and Trash, and `?7` lists the folders this device leaves
/// out. `?8` allows prefetching full messages with attachments.
const BODY_DOWNLOAD_QUEUE: &str = "SELECT m.id, COALESCE(m.size, 0) FROM messages m
     LEFT JOIN sync_failures sf ON sf.stage = 'content' AND sf.message_id = m.id
     WHERE m.account_id = ?1 AND m.ews_id IS NOT NULL AND m.body_state = 'none'
       AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
       AND (?4 IS NULL OR COALESCE(m.internal_date, m.date) >= ?4)
       AND COALESCE(m.size, 0) <= ?5
       AND (?8 OR m.has_attachments = 0)
       AND (m.folder_id IS NOT NULL AND m.folder_id IN
         (SELECT id FROM folders WHERE account_id = ?1 AND role = 'inbox')) = ?6
       AND (m.folder_id IS NULL OR m.folder_id NOT IN
         (SELECT id FROM folders WHERE account_id = ?1 AND role IN ('spam', 'trash')))
       AND (m.folder_id IS NULL OR m.folder_id NOT IN (SELECT value FROM json_each(?7)))
     ORDER BY m.date DESC, m.id DESC LIMIT ?2";

/// Up to `limit` messages of an Exchange account whose bodies download
/// ahead of time: the Inbox's newest first, then the rest newest first,
/// inside the mail history from `since`, up to `largest` bytes, and outside
/// the folders `left_out` this device leaves out (#253). Spam and Trash wait
/// for an open.
pub fn body_download_queue(
    conn: &Connection,
    account_id: i64,
    since: Option<i64>,
    largest: i64,
    limit: i64,
    left_out: &[i64],
    include_attachments: bool,
) -> Result<Vec<QueuedBody>> {
    let left_out = serde_json::to_string(left_out)?;
    let mut stmt = conn.prepare_cached(BODY_DOWNLOAD_QUEUE)?;
    let mut queue = Vec::new();
    for inbox in [true, false] {
        let wanted = limit - queue.len() as i64;
        if wanted <= 0 {
            break;
        }
        let rows = stmt.query_map(
            params![
                account_id,
                wanted,
                now_ms(),
                since,
                largest,
                inbox,
                left_out,
                include_attachments
            ],
            |row| {
                Ok(QueuedBody {
                    message_id: row.get(0)?,
                    size: row.get(1)?,
                })
            },
        )?;
        for row in rows {
            queue.push(row?);
        }
    }
    Ok(queue)
}

#[cfg(test)]
#[path = "ews_tests.rs"]
mod tests;
