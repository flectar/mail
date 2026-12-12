//! Exchange accounts: the EWS sync states, which local folder each EWS
//! folder stands for, and which local message each EWS item became.

use crate::error::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// The folder hierarchy's sync state, or `None` before the first complete sync.
pub fn hierarchy_state(conn: &Connection, account_id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT sync_state FROM ews_sync_state WHERE account_id = ?1 AND folder_id = 0",
        [account_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn set_hierarchy_state(conn: &Connection, account_id: i64, state: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO ews_sync_state (account_id, folder_id, sync_state) VALUES (?1, 0, ?2)
         ON CONFLICT(account_id, folder_id) DO UPDATE SET sync_state = excluded.sync_state",
        params![account_id, state],
    )?;
    Ok(())
}

/// One folder's item sync state.
pub fn folder_state(conn: &Connection, account_id: i64, folder_id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT sync_state FROM ews_sync_state WHERE account_id = ?1 AND folder_id = ?2",
        params![account_id, folder_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn set_folder_state(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    state: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO ews_sync_state (account_id, folder_id, sync_state) VALUES (?1, ?2, ?3)
         ON CONFLICT(account_id, folder_id) DO UPDATE SET sync_state = excluded.sync_state",
        params![account_id, folder_id, state],
    )?;
    Ok(())
}

/// Records which local folder an EWS folder stands for.
pub fn set_folder(
    conn: &Connection,
    account_id: i64,
    ews_id: &str,
    folder_id: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO ews_folders (account_id, ews_id, folder_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(account_id, ews_id) DO UPDATE SET folder_id = excluded.folder_id",
        params![account_id, ews_id, folder_id],
    )?;
    Ok(())
}

/// The local folder an EWS folder stands for.
pub fn folder_local_id(
    conn: &Connection,
    account_id: i64,
    ews_id: &str,
) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT folder_id FROM ews_folders WHERE account_id = ?1 AND ews_id = ?2",
        params![account_id, ews_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// The EWS folder a local folder stands for.
pub fn folder_id(conn: &Connection, account_id: i64, folder_id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT ews_id FROM ews_folders WHERE account_id = ?1 AND folder_id = ?2",
        params![account_id, folder_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// The EWS item a local message came from, when it came from Exchange.
pub fn item_for_message(conn: &Connection, message_id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT item_id FROM ews_items WHERE message_id = ?1 LIMIT 1",
        [message_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Every EWS folder of the account, with the local folder it stands for.
pub fn list(conn: &Connection, account_id: i64) -> Result<Vec<(String, i64)>> {
    let mut stmt =
        conn.prepare("SELECT ews_id, folder_id FROM ews_folders WHERE account_id = ?1")?;
    let rows = stmt
        .query_map([account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Lets go of the folders that sit under a folder the server no longer has,
/// marking them gone like their parent. Returns how many were let go of.
pub fn drop_folders_under_missing(conn: &Connection, account_id: i64) -> Result<usize> {
    conn.execute(
        "UPDATE folders SET missing_on_server = 1
         WHERE id IN (SELECT child.folder_id FROM ews_folders child
                      JOIN folders folder ON folder.id = child.folder_id
                      JOIN folders parent ON parent.id = folder.parent_id
                      WHERE child.account_id = ?1 AND parent.missing_on_server = 1)",
        [account_id],
    )?;
    let dropped = conn.execute(
        "DELETE FROM ews_folders
         WHERE account_id = ?1 AND folder_id IN (
             SELECT folder.id FROM folders folder
             JOIN folders parent ON parent.id = folder.parent_id
             WHERE parent.missing_on_server = 1)",
        [account_id],
    )?;
    Ok(dropped)
}

/// The folder is gone from the server: its local copy is marked so.
pub fn drop_folder(conn: &Connection, account_id: i64, ews_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE folders SET missing_on_server = 1
         WHERE id = (SELECT folder_id FROM ews_folders WHERE account_id = ?1 AND ews_id = ?2)",
        params![account_id, ews_id],
    )?;
    conn.execute(
        "DELETE FROM ews_folders WHERE account_id = ?1 AND ews_id = ?2",
        params![account_id, ews_id],
    )?;
    Ok(())
}

/// The EWS item a local message came from, with its change key, preferring
/// the copy in `folder_id` when one is given.
pub fn item_id(
    conn: &Connection,
    message_id: i64,
    folder_id: Option<i64>,
) -> Result<Option<(String, Option<String>)>> {
    conn.query_row(
        "SELECT item_id, change_key FROM ews_items WHERE message_id = ?1
         ORDER BY (folder_id = ?2) DESC, folder_id
         LIMIT 1",
        params![message_id, folder_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(Into::into)
}

/// The local message an EWS item became, if it is kept here.
pub fn message_for_item(conn: &Connection, account_id: i64, item_id: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT message_id FROM ews_items
         WHERE account_id = ?1 AND item_id = ?2 AND message_id IS NOT NULL
         LIMIT 1",
        params![account_id, item_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Remembers which message an EWS item became.
pub fn record_item(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    item_id: &str,
    change_key: Option<&str>,
    message_id: Option<i64>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO ews_items (account_id, folder_id, item_id, change_key, message_id)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(account_id, folder_id, item_id)
         DO UPDATE SET message_id = excluded.message_id,
                       change_key = excluded.change_key",
        params![account_id, folder_id, item_id, change_key, message_id],
    )?;
    Ok(())
}

/// Keeps the change key an item had when it was last fetched.
pub fn set_change_key(
    conn: &Connection,
    account_id: i64,
    item_id: &str,
    change_key: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE ews_items SET change_key = ?3
         WHERE account_id = ?1 AND item_id = ?2",
        params![account_id, item_id, change_key],
    )?;
    Ok(())
}

/// Applies a server read-flag change to the message an item became.
pub fn set_item_read(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    item_id: &str,
    is_read: bool,
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET is_read = ?4
         WHERE id = (SELECT message_id FROM ews_items
                     WHERE account_id = ?1 AND folder_id = ?2 AND item_id = ?3)
           AND is_read <> ?4",
        params![account_id, folder_id, item_id, is_read],
    )?;
    Ok(())
}

/// Removes the message an EWS item became, and the item.
pub fn delete_item(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    item_id: &str,
) -> Result<()> {
    let message_id: Option<Option<i64>> = conn
        .query_row(
            "SELECT message_id FROM ews_items
             WHERE account_id = ?1 AND folder_id = ?2 AND item_id = ?3",
            params![account_id, folder_id, item_id],
            |row| row.get(0),
        )
        .optional()?;
    conn.execute(
        "DELETE FROM ews_items WHERE account_id = ?1 AND folder_id = ?2 AND item_id = ?3",
        params![account_id, folder_id, item_id],
    )?;
    let Some(Some(message_id)) = message_id else {
        return Ok(());
    };
    // A server-side move deletes the item in one folder and creates it in
    // another. The message stays when another folder's item still stands for
    // it, or when the local row already moved elsewhere (the user moved it in
    // this app, which queued the server's side).
    let still_mapped: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM ews_items WHERE message_id = ?1)",
        [message_id],
        |row| row.get(0),
    )?;
    let local_folder: Option<Option<i64>> = conn
        .query_row(
            "SELECT folder_id FROM messages WHERE id = ?1",
            [message_id],
            |row| row.get(0),
        )
        .optional()?;
    if still_mapped || local_folder.flatten() != Some(folder_id) {
        return Ok(());
    }
    super::messages::delete(conn, message_id)?;
    Ok(())
}
