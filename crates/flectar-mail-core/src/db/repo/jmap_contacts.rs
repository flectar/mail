//! Contacts of JMAP accounts (RFC 9610) as this device keeps them: where
//! each account keeps them on its server, its address books, and its cards
//! with the entries that show them (see migrations 95 and 96). A change of
//! an entry waits in its card until it uploads, as with CardDAV (see
//! repo::carddav).

use super::contact_entries;
use crate::carddav::vcard::{self, Card};
use crate::error::{CoreError, Result};
use crate::jscontact::changes;
use crate::models::JmapContacts;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::HashSet;

/// Where an account's contacts are on its server, and how far their sync
/// got: the states of its address books and of its cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactAccount {
    pub remote_account_id: String,
    pub book_state: Option<String>,
    pub card_state: Option<String>,
    /// Whether they sync on this device, as the switch in the account's
    /// settings says.
    pub enabled: bool,
}

/// An address book as the server describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Book {
    pub remote_id: String,
    pub name: String,
    pub sort_order: i64,
    pub is_default: bool,
    pub is_subscribed: bool,
    pub may_write: bool,
}

/// Where an account's contacts are, if this device keeps them.
pub fn account(conn: &Connection, account_id: i64) -> Result<Option<ContactAccount>> {
    Ok(conn
        .query_row(
            "SELECT remote_account_id, book_state, card_state, enabled FROM jmap_contact_accounts
             WHERE account_id = ?1",
            [account_id],
            |row| {
                Ok(ContactAccount {
                    remote_account_id: row.get(0)?,
                    book_state: row.get(1)?,
                    card_state: row.get(2)?,
                    enabled: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Records that the server offers contacts for the account in
/// `remote_account_id`, and where they are, so that this device keeps
/// them or goes on keeping them. The cards of another remote account are
/// other cards, so a new one starts over without them.
pub fn open(conn: &Connection, account_id: i64, remote_account_id: &str) -> Result<ContactAccount> {
    match account(conn, account_id)? {
        Some(current) if current.remote_account_id == remote_account_id => {
            conn.execute(
                "UPDATE jmap_contact_accounts SET available = 1 WHERE account_id = ?1",
                [account_id],
            )?;
            Ok(current)
        }
        Some(current) => {
            forget(conn, account_id)?;
            conn.execute(
                "UPDATE jmap_contact_accounts SET remote_account_id = ?2, available = 1
                 WHERE account_id = ?1",
                params![account_id, remote_account_id],
            )?;
            Ok(ContactAccount {
                remote_account_id: remote_account_id.to_owned(),
                book_state: None,
                card_state: None,
                enabled: current.enabled,
            })
        }
        None => {
            conn.execute(
                "INSERT INTO jmap_contact_accounts (account_id, remote_account_id) VALUES (?1, ?2)",
                params![account_id, remote_account_id],
            )?;
            Ok(ContactAccount {
                remote_account_id: remote_account_id.to_owned(),
                book_state: None,
                card_state: None,
                enabled: true,
            })
        }
    }
}

/// Forgets an account's JMAP contacts with the entries that showed them, as
/// when another way of syncing them takes over. Changes that never reached
/// the server stay on this device, in contacts kept from the account that
/// the same card links again. Returns whether it had any.
pub fn forget(conn: &Connection, account_id: i64) -> Result<bool> {
    // Deleting an entry deletes its card, so this looks first.
    let had: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards WHERE account_id = ?1)",
        [account_id],
        |row| row.get(0),
    )?;
    keep_unsynced(conn, account_id)?;
    conn.execute(
        "UPDATE contact_entries SET detached_from = (SELECT email FROM accounts WHERE id = ?1),
           detached_revision = revision
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1 AND dirty = 1)",
        [account_id],
    )?;
    conn.execute(
        "DELETE FROM contact_entries
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1 AND dirty = 0)",
        [account_id],
    )?;
    clear(conn, account_id)?;
    Ok(had)
}

/// Drops the account's cards, whose entries the caller has dealt with, and
/// its address books, so that their sync starts over, and the error of the
/// last one. The account's row stays, with whether the server offers
/// contacts and whether they sync on this device.
fn clear(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute("DELETE FROM jmap_cards WHERE account_id = ?1", [account_id])?;
    conn.execute(
        "DELETE FROM jmap_address_books WHERE account_id = ?1",
        [account_id],
    )?;
    conn.execute(
        "UPDATE jmap_contact_accounts
         SET book_state = NULL, card_state = NULL, last_error = NULL
         WHERE account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// Turns the account's contacts on or off on this device. Off, they stay
/// as they are and changes made here wait. Either way, why their last sync
/// failed no longer says how they sync. Returns false when the server
/// never offered them.
pub fn set_enabled(conn: &Connection, account_id: i64, enabled: bool) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE jmap_contact_accounts SET enabled = ?2, last_error = NULL WHERE account_id = ?1",
        params![account_id, enabled],
    )? > 0)
}

/// Whether the account's server offers contacts, as the last sync found.
pub fn is_offered(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_contact_accounts
          WHERE account_id = ?1 AND available = 1)",
        [account_id],
        |row| row.get(0),
    )?)
}

/// Whether the server offers contacts for the account and their last sync went
/// through.
pub fn in_order(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_contact_accounts
          WHERE account_id = ?1 AND available = 1 AND last_error IS NULL
            AND last_synced_at IS NOT NULL)",
        [account_id],
        |row| row.get(0),
    )?)
}

/// The accounts whose servers offer contacts, and whether they sync on
/// this device.
pub fn offered(conn: &Connection) -> Result<Vec<JmapContacts>> {
    Ok(conn
        .prepare(
            "SELECT account_id, enabled, last_error FROM jmap_contact_accounts
             WHERE available = 1 ORDER BY account_id",
        )?
        .query_map([], |row| {
            Ok(JmapContacts {
                account_id: row.get(0)?,
                enabled: row.get(1)?,
                last_error: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Drops the entries whose deletion never reached the server, and marks the
/// others whose changes didn't, as the account's contacts leave its sync.
fn keep_unsynced(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM contact_entries
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1 AND deleted = 1)",
        [account_id],
    )?;
    conn.execute(
        "UPDATE contact_entries SET detached_unsynced = 1
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1 AND dirty = 1)",
        [account_id],
    )?;
    Ok(())
}

/// Records that the server stopped offering the account's contacts, whose
/// entries stay, unavailable, or offers them again. Returns whether that
/// changed.
pub fn set_available(conn: &Connection, account_id: i64, available: bool) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE jmap_contact_accounts SET available = ?2
         WHERE account_id = ?1 AND available <> ?2",
        params![account_id, available],
    )? > 0)
}

pub fn set_book_state(conn: &Connection, account_id: i64, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET book_state = ?2 WHERE account_id = ?1",
        params![account_id, state],
    )?;
    Ok(())
}

/// Records how far the account's cards are synced, `None` to list them in
/// full next time.
pub fn set_card_state(conn: &Connection, account_id: i64, state: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET card_state = ?2 WHERE account_id = ?1",
        params![account_id, state],
    )?;
    Ok(())
}

/// Has the next sync of the account's contacts list its address books and
/// their cards again, as someone else signs in to its server, who may see
/// others there.
pub fn list_again(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET book_state = NULL, card_state = NULL
         WHERE account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// Records the outcome of a sync: when it finished, or why it failed.
pub fn finish(conn: &Connection, account_id: i64, error: Option<&str>, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts
         SET last_error = ?2, last_synced_at = CASE WHEN ?2 IS NULL THEN ?3 ELSE last_synced_at END
         WHERE account_id = ?1",
        params![account_id, error, at],
    )?;
    Ok(())
}

/// What storing address books changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BooksPut {
    /// Whether an address book is new or reads differently.
    pub changed: bool,
    /// The address books that came here, by remote id: new ones, and those
    /// the user subscribed to that were left out before.
    pub arrived: HashSet<String>,
}

/// Stores address books the server listed or changed.
pub fn put_books(conn: &Connection, account_id: i64, books: &[Book]) -> Result<BooksPut> {
    let mut put = BooksPut::default();
    for book in books {
        let stored = conn
            .query_row(
                "SELECT name, sort_order, is_default, is_subscribed, may_write
                 FROM jmap_address_books WHERE account_id = ?1 AND remote_id = ?2",
                params![account_id, book.remote_id],
                |row| {
                    Ok(Book {
                        remote_id: book.remote_id.clone(),
                        name: row.get(0)?,
                        sort_order: row.get(1)?,
                        is_default: row.get(2)?,
                        is_subscribed: row.get(3)?,
                        may_write: row.get(4)?,
                    })
                },
            )
            .optional()?;
        if stored.as_ref() == Some(book) {
            continue;
        }
        put.changed = true;
        if book.is_subscribed && stored.is_none_or(|stored| !stored.is_subscribed) {
            put.arrived.insert(book.remote_id.clone());
        }
        conn.execute(
            "INSERT INTO jmap_address_books
               (account_id, remote_id, name, sort_order, is_default, is_subscribed, may_write)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (account_id, remote_id) DO UPDATE SET name = excluded.name,
               sort_order = excluded.sort_order, is_default = excluded.is_default,
               is_subscribed = excluded.is_subscribed, may_write = excluded.may_write",
            params![
                account_id,
                book.remote_id,
                book.name,
                book.sort_order,
                book.is_default,
                book.is_subscribed,
                book.may_write
            ],
        )?;
    }
    Ok(put)
}

/// Removes address books the server no longer has, or with `keep`, every
/// one it didn't list. Cards keep their other address books. Returns
/// whether it removed any.
pub fn remove_books(
    conn: &Connection,
    account_id: i64,
    remote_ids: &[String],
    keep: bool,
) -> Result<bool> {
    let listed = remote_ids.iter().collect::<HashSet<_>>();
    let stored = conn
        .prepare("SELECT id, remote_id FROM jmap_address_books WHERE account_id = ?1")?
        .query_map([account_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut removed = false;
    for (id, remote_id) in stored {
        if listed.contains(&remote_id) != keep {
            conn.execute("DELETE FROM jmap_address_books WHERE id = ?1", [id])?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Links each card to the address books its JSON names that this device
/// has since come to know, as a card can name one that is new on the
/// server before the address book changes show it.
pub fn relink_cards(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO jmap_card_books (card_id, book_id)
         SELECT c.id, b.id FROM jmap_cards c, json_each(c.card, '$.addressBookIds') j
         JOIN jmap_address_books b ON b.account_id = c.account_id AND b.remote_id = j.key
         WHERE c.account_id = ?1 AND j.type = 'true'
         UNION ALL
         SELECT c.id, b.id FROM jmap_cards c
         JOIN jmap_address_books b ON b.account_id = c.account_id
           AND b.remote_id = c.card ->> '$.addressBookId'
         WHERE c.account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// The address books of the account this device knows, by remote id.
pub fn known_books(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare("SELECT remote_id FROM jmap_address_books WHERE account_id = ?1")?
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The address books of the account the user subscribed to, by remote id.
pub fn subscribed_books(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare(
            "SELECT remote_id FROM jmap_address_books
             WHERE account_id = ?1 AND is_subscribed = 1",
        )?
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Removes the cards no address book the user subscribed to holds any
/// more, with their entries, except those whose changes wait to upload.
/// Returns whether there were any.
pub fn remove_unsubscribed(conn: &Connection, account_id: i64) -> Result<bool> {
    let cards = conn
        .prepare(
            "SELECT id, entry_id FROM jmap_cards c WHERE account_id = ?1 AND dirty = 0
               AND NOT EXISTS (
                 SELECT 1 FROM jmap_card_books l JOIN jmap_address_books b ON b.id = l.book_id
                 WHERE l.card_id = c.id AND b.is_subscribed = 1)",
        )?
        .query_map([account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (card, entry) in &cards {
        forget_card(conn, *card, *entry)?;
    }
    Ok(!cards.is_empty())
}

/// The account's cards on this device that the server has, by remote id.
pub fn card_ids(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare(
            "SELECT remote_id FROM jmap_cards WHERE account_id = ?1 AND remote_id IS NOT NULL",
        )?
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether a change of the card waits to upload.
pub fn has_change(conn: &Connection, account_id: i64, remote_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT dirty FROM jmap_cards WHERE account_id = ?1 AND remote_id = ?2",
            params![account_id, remote_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// The versions of a card this device keeps, as the server sent them, with
/// the vCards that show them: the one its entry shows and one in conflict
/// with a change. A photo the server keeps as a blob is in them as data.
pub fn shown_versions(
    conn: &Connection,
    account_id: i64,
    remote_id: &str,
) -> Result<Vec<(String, String)>> {
    let versions = conn
        .query_row(
            "SELECT c.card, e.document, c.conflict_card, c.conflict_document
             FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.account_id = ?1 AND c.remote_id = ?2",
            params![account_id, remote_id],
            |row| {
                Ok([
                    (
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ),
                    (
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ),
                ])
            },
        )
        .optional()?;
    Ok(versions
        .into_iter()
        .flatten()
        .filter_map(|(card, document)| Some((card?, document?)))
        .collect())
}

/// A card as this device keeps it.
struct Stored {
    id: i64,
    entry: Option<i64>,
    document: Option<String>,
    card: Option<String>,
    dirty: bool,
    deleted: bool,
    conflict_card: Option<String>,
    conflict_deleted: bool,
}

impl Stored {
    fn find(conn: &Connection, account_id: i64, remote_id: &str) -> Result<Option<Self>> {
        Ok(conn
            .query_row(
                "SELECT c.id, c.entry_id, e.document, c.card, c.dirty, c.deleted,
                        c.conflict_card, c.conflict_deleted
                 FROM jmap_cards c LEFT JOIN contact_entries e ON e.id = c.entry_id
                 WHERE c.account_id = ?1 AND c.remote_id = ?2",
                params![account_id, remote_id],
                |row| {
                    Ok(Self {
                        id: row.get(0)?,
                        entry: row.get(1)?,
                        document: row.get(2)?,
                        card: row.get(3)?,
                        dirty: row.get(4)?,
                        deleted: row.get(5)?,
                        conflict_card: row.get(6)?,
                        conflict_deleted: row.get(7)?,
                    })
                },
            )
            .optional()?)
    }
}

/// Shows a card the server sent: `card` is its JSON, kept as is, and
/// `converted` the card as a vCard, or why it couldn't be converted, in
/// which case an entry it had keeps its last good version. A change of the
/// entry that waits to upload stays: merged with the server's when they
/// change different members, and otherwise beside it for the user to
/// choose. A card no entry shows yet goes into a contact made on this
/// device with its UID, as when the answer to its creation got lost, or
/// into a contact kept on this device from this account (see
/// [`note_kept_contacts`]), or else into a new entry. Returns whether an
/// entry changed.
pub fn put_card(
    conn: &Connection,
    account_id: i64,
    remote_id: &str,
    card: &str,
    books: &[String],
    converted: std::result::Result<&Card, &str>,
) -> Result<bool> {
    let (card_id, changed) = match Stored::find(conn, account_id, remote_id)? {
        Some(stored) if stored.entry.is_some() && stored.dirty => {
            (stored.id, put_over_change(conn, &stored, card, converted)?)
        }
        Some(stored) if stored.entry.is_some() => {
            (stored.id, put_over(conn, &stored, card, converted)?)
        }
        stored => put_new(
            conn,
            account_id,
            remote_id,
            stored.map(|stored| stored.id),
            card,
            converted,
        )?,
    };
    conn.execute("DELETE FROM jmap_card_books WHERE card_id = ?1", [card_id])?;
    for book in books {
        conn.execute(
            "INSERT OR IGNORE INTO jmap_card_books (card_id, book_id)
             SELECT ?1, id FROM jmap_address_books WHERE account_id = ?2 AND remote_id = ?3",
            params![card_id, account_id, book],
        )?;
    }
    Ok(changed)
}

/// Shows the server's version of a card whose entry has no change waiting.
fn put_over(
    conn: &Connection,
    stored: &Stored,
    card: &str,
    converted: std::result::Result<&Card, &str>,
) -> Result<bool> {
    let converted = match converted {
        Ok(converted) => converted,
        Err(error) => {
            conn.execute(
                "UPDATE jmap_cards SET card = ?2, last_error = ?3 WHERE id = ?1",
                params![stored.id, card, error],
            )?;
            return Ok(false);
        }
    };
    let changed = !stored
        .document
        .as_deref()
        .is_some_and(|document| vcard::equivalent(document, converted.document()));
    if changed {
        contact_entries::store(conn, stored.entry, converted)?;
    }
    conn.execute(
        "UPDATE jmap_cards SET card = ?2, last_error = NULL WHERE id = ?1",
        params![stored.id, card],
    )?;
    Ok(changed)
}

/// Shows the server's version of a card whose entry has a change waiting.
fn put_over_change(
    conn: &Connection,
    stored: &Stored,
    card: &str,
    converted: std::result::Result<&Card, &str>,
) -> Result<bool> {
    let converted = match converted {
        Ok(converted) => converted,
        // The change waits for a version it can go to.
        Err(error) => {
            conn.execute(
                "UPDATE jmap_cards SET last_error = ?2 WHERE id = ?1",
                params![stored.id, error],
            )?;
            return Ok(false);
        }
    };
    let known = |version: &Option<String>| {
        version
            .as_deref()
            .is_some_and(|known| same_json(known, card))
    };
    if known(&stored.conflict_card) {
        conn.execute(
            "UPDATE jmap_cards SET last_error = NULL WHERE id = ?1",
            [stored.id],
        )?;
        return Ok(false);
    }
    if stored.conflict_card.is_none() && known(&stored.card) {
        // The server still has the version the change goes to, so a card
        // that seemed gone is back.
        conn.execute(
            "UPDATE jmap_cards SET conflict_deleted = 0, last_error = NULL WHERE id = ?1",
            [stored.id],
        )?;
        if stored.conflict_deleted {
            bump_entry_revision(conn, stored.entry)?;
        }
        return Ok(stored.conflict_deleted);
    }
    let in_conflict = stored.conflict_card.is_some() || stored.conflict_deleted;
    let merged = match (&stored.card, &stored.document) {
        (Some(base), Some(document)) if !in_conflict && !stored.deleted => {
            serde_json::from_str(base)
                .ok()
                .and_then(|base| changes::rebase(&base, converted.document(), document).ok())
                .flatten()
                .and_then(|merged| Card::parse(merged).ok())
        }
        _ => None,
    };
    match merged {
        Some(merged) => {
            contact_entries::store(conn, stored.entry, &merged)?;
            conn.execute(
                "UPDATE jmap_cards SET card = ?2, last_error = NULL WHERE id = ?1",
                params![stored.id, card],
            )?;
        }
        None => {
            conn.execute(
                "UPDATE jmap_cards SET conflict_card = ?2, conflict_document = ?3,
                   conflict_deleted = 0, last_error = NULL
                 WHERE id = ?1",
                params![stored.id, card, converted.document()],
            )?;
            bump_entry_revision(conn, stored.entry)?;
        }
    }
    Ok(true)
}

/// Shows a card no entry shows, as `row` when it has one already.
fn put_new(
    conn: &Connection,
    account_id: i64,
    remote_id: &str,
    row: Option<i64>,
    card: &str,
    converted: std::result::Result<&Card, &str>,
) -> Result<(i64, bool)> {
    let insert = |entry: Option<i64>, error: Option<&str>| -> Result<i64> {
        Ok(conn.query_row(
            "INSERT INTO jmap_cards (account_id, remote_id, entry_id, card, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (account_id, remote_id) DO UPDATE SET entry_id = excluded.entry_id,
               card = excluded.card, last_error = excluded.last_error
             RETURNING id",
            params![account_id, remote_id, entry, card, error],
            |row| row.get(0),
        )?)
    };
    let converted = match converted {
        Ok(converted) => converted,
        Err(error) => return Ok((insert(None, Some(error))?, false)),
    };
    if let Some(uid) = vcard::uid(converted.document()) {
        if let Some((made, entry)) = made_here(conn, account_id, &uid)? {
            if let Some(row) = row {
                conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [row])?;
            }
            return Ok((made, link(conn, made, entry, remote_id, card, converted)?));
        }
        if let Some(entry) = kept(conn, account_id, &uid)? {
            let id = insert(Some(entry), None)?;
            return Ok((id, link(conn, id, entry, remote_id, card, converted)?));
        }
    }
    let entry = contact_entries::store(conn, None, converted)?;
    Ok((insert(Some(entry), None)?, true))
}

/// A contact made on this device for the account, with this UID, that
/// waits for the server to create its card.
fn made_here(conn: &Connection, account_id: i64, uid: &str) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .query_row(
            "SELECT c.id, c.entry_id FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.account_id = ?1 AND c.remote_id IS NULL AND e.uid = ?2
             ORDER BY c.id LIMIT 1",
            params![account_id, uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// A contact kept on this device from the account (see
/// [`note_kept_contacts`]) with this UID that shows no other card.
fn kept(conn: &Connection, account_id: i64, uid: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM contact_entries e WHERE uid = ?1
               AND detached_from = (SELECT email FROM accounts WHERE id = ?2) COLLATE NOCASE
               AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
               AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
             ORDER BY id LIMIT 1",
            params![uid, account_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Makes `entry`, a contact the card didn't show yet, show it in the row
/// `card_id`. The server's version replaces a contact kept from the account
/// that didn't change here since (see [`note_kept_contacts`]), even where it
/// writes the same fields another way, as a server does that showed the
/// contact over CardDAV. It replaces any other contact whose fields are the
/// same, and otherwise waits beside it for the user to choose, as nothing
/// tells which is newer. Returns whether the entry changed.
fn link(
    conn: &Connection,
    card_id: i64,
    entry: i64,
    remote_id: &str,
    card: &str,
    converted: &Card,
) -> Result<bool> {
    let (document, unchanged): (String, bool) = conn.query_row(
        "SELECT document, detached_unsynced = 0 AND detached_revision IS revision
         FROM contact_entries WHERE id = ?1",
        [entry],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    conn.execute(
        "UPDATE contact_entries SET detached_unsynced = 0, detached_from = NULL,
           detached_revision = NULL
         WHERE id = ?1",
        [entry],
    )?;
    let same = unchanged
        || Card::parse(document.as_str())
            .is_ok_and(|local| contact_entries::same_fields(local.record(), converted.record()));
    if !same {
        conn.execute(
            "UPDATE jmap_cards SET remote_id = ?2, entry_id = ?3, card = ?4, dirty = 1,
               refused = NULL, last_error = NULL, conflict_card = ?4, conflict_document = ?5,
               conflict_deleted = 0
             WHERE id = ?1",
            params![card_id, remote_id, entry, card, converted.document()],
        )?;
        bump_entry_revision(conn, Some(entry))?;
        return Ok(true);
    }
    conn.execute(
        "UPDATE jmap_cards SET remote_id = ?2, entry_id = ?3, card = ?4, dirty = 0, deleted = 0,
           refused = NULL, last_error = NULL, conflict_card = NULL, conflict_document = NULL,
           conflict_deleted = 0
         WHERE id = ?1",
        params![card_id, remote_id, entry, card],
    )?;
    if vcard::equivalent(&document, converted.document()) {
        return Ok(false);
    }
    contact_entries::store(conn, Some(entry), converted)?;
    Ok(true)
}

/// Whether two JSON texts hold the same value.
fn same_json(a: &str, b: &str) -> bool {
    a == b
        || serde_json::from_str::<Value>(a)
            .ok()
            .zip(serde_json::from_str::<Value>(b).ok())
            .is_some_and(|(a, b)| a == b)
}

fn bump_entry_revision(conn: &Connection, entry: Option<i64>) -> Result<()> {
    if let Some(entry) = entry {
        conn.execute(
            "UPDATE contact_entries SET revision = revision + 1 WHERE id = ?1",
            [entry],
        )?;
    }
    Ok(())
}

/// Removes a card the server no longer has, with its entry, or makes a
/// change of it that waits to upload a conflict. Returns whether an entry
/// changed.
pub fn remove_card(conn: &Connection, account_id: i64, remote_id: &str) -> Result<bool> {
    let Some(stored) = Stored::find(conn, account_id, remote_id)? else {
        return Ok(false);
    };
    if stored.dirty && !stored.deleted && stored.entry.is_some() {
        if stored.conflict_deleted {
            return Ok(false);
        }
        conn.execute(
            "UPDATE jmap_cards SET conflict_deleted = 1, conflict_card = NULL,
               conflict_document = NULL, last_error = NULL
             WHERE id = ?1",
            [stored.id],
        )?;
        bump_entry_revision(conn, stored.entry)?;
        return Ok(true);
    }
    forget_card(conn, stored.id, stored.entry)
}

/// Removes a card and its entry. Returns whether it had one.
fn forget_card(conn: &Connection, card_id: i64, entry: Option<i64>) -> Result<bool> {
    if let Some(entry) = entry {
        conn.execute("DELETE FROM contact_entries WHERE id = ?1", [entry])?;
    }
    conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [card_id])?;
    Ok(entry.is_some())
}

/// A change of a contact to upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub id: i64,
    /// The card's id on the server, `None` for a contact made on this
    /// device that the server has no card of yet.
    pub remote_id: Option<String>,
    /// The card as the server last sent it, which the change is to.
    pub card: Option<String>,
    /// The vCard of the entry.
    pub document: String,
    pub deleted: bool,
    pub revision: i64,
}

/// The changes of an account's contacts ready to upload, the earliest
/// first, but none in `skipped`: at most `limit`, and as many more than
/// one as `budget` bytes of cards hold. Conflicts, and cards whose last
/// version couldn't be read, wait for the user or the server. A refused
/// change goes again, as the server may take it now.
pub fn pending_uploads(
    conn: &Connection,
    account_id: i64,
    skipped: &[i64],
    limit: usize,
    budget: usize,
) -> Result<Vec<Upload>> {
    const READY: &str = "FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
         JOIN jmap_contact_accounts a ON a.account_id = c.account_id
         WHERE c.account_id = ?1 AND a.available = 1 AND c.dirty = 1
           AND c.last_error IS NULL AND c.conflict_card IS NULL AND c.conflict_deleted = 0
           AND (c.remote_id IS NULL OR EXISTS (
             SELECT 1 FROM jmap_card_books l JOIN jmap_address_books b ON b.id = l.book_id
             WHERE l.card_id = c.id AND b.may_write = 1))
           AND c.id NOT IN (SELECT value FROM json_each(?2))";
    let skipped = serde_json::to_string(skipped)?;
    let sizes = conn
        .prepare(&format!(
            "SELECT c.id, length(e.document) + COALESCE(length(c.card), 0) {READY}
             ORDER BY c.id LIMIT ?3"
        ))?
        .query_map(params![account_id, skipped, limit as i64], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut total: usize = 0;
    let ids = sizes
        .into_iter()
        .take_while(|(_, size)| {
            let first = total == 0;
            total = total.saturating_add(usize::try_from(*size).unwrap_or(usize::MAX).max(1));
            first || total <= budget
        })
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    let mut statement = conn.prepare(
        "SELECT c.id, c.remote_id, c.card, e.document, c.deleted, c.revision
         FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
         WHERE c.id IN (SELECT value FROM json_each(?1)) ORDER BY c.id",
    )?;
    Ok(statement
        .query_map([serde_json::to_string(&ids)?], |row| {
            Ok(Upload {
                id: row.get(0)?,
                remote_id: row.get(1)?,
                card: row.get(2)?,
                document: row.get(3)?,
                deleted: row.get(4)?,
                revision: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The address book that is to hold the card of a new contact: the one it
/// was made for while the user subscribes to it and may add to it, or else
/// the account's default such one, which it then goes to. `None` when the
/// account has none.
pub fn creation_book(conn: &Connection, account_id: i64, card_id: i64) -> Result<Option<String>> {
    let Some((book, remote_id)) = conn
        .query_row(
            "SELECT b.id, b.remote_id FROM jmap_address_books b
             LEFT JOIN jmap_card_books l ON l.book_id = b.id AND l.card_id = ?2
             WHERE b.account_id = ?1 AND b.is_subscribed = 1 AND b.may_write = 1
             ORDER BY l.card_id IS NULL, b.is_default DESC, b.sort_order, b.id LIMIT 1",
            params![account_id, card_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    conn.execute(
        "DELETE FROM jmap_card_books WHERE card_id = ?1 AND book_id <> ?2",
        params![card_id, book],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO jmap_card_books (card_id, book_id) VALUES (?1, ?2)",
        params![card_id, book],
    )?;
    Ok(Some(remote_id))
}

/// Whether the server's cards name their one address book in
/// `addressBookId`, as Cyrus 3.12 does, which RFC 9610 replaced with
/// `addressBookIds`, or `None` while none of its cards is here.
pub fn names_one_book(conn: &Connection, account_id: i64) -> Result<Option<bool>> {
    // A server names them one way only.
    Ok(conn
        .query_row(
            "SELECT card ->> '$.addressBookId' IS NOT NULL FROM jmap_cards
             WHERE account_id = ?1 AND card IS NOT NULL LIMIT 1",
            [account_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether the card is of a contact made on this device that the server
/// has no card of yet.
pub fn is_new(conn: &Connection, account_id: i64, card_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards
           WHERE id = ?1 AND account_id = ?2 AND remote_id IS NULL)",
        params![card_id, account_id],
        |row| row.get(0),
    )?)
}

/// Records that the server took a change: created the card of a new
/// contact as `remote_id`, or updated it, which is now `card`. A change
/// made since `revision` still waits.
pub fn uploaded(
    conn: &Connection,
    card_id: i64,
    revision: i64,
    remote_id: &str,
    card: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE jmap_cards SET remote_id = ?2, card = ?3, refused = NULL,
           dirty = CASE WHEN revision = ?4 THEN 0 ELSE 1 END
         WHERE id = ?1",
        params![card_id, remote_id, card, revision],
    )?;
    Ok(())
}

/// Forgets a card the server destroyed as asked, with its entry.
pub fn destroyed(conn: &Connection, card_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM contact_entries WHERE id = (SELECT entry_id FROM jmap_cards WHERE id = ?1)",
        [card_id],
    )?;
    conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [card_id])?;
    Ok(())
}

/// Records why the server refused a change, which goes again next time.
/// Returns whether that changed.
pub fn refused(conn: &Connection, card_id: i64, reason: &str) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE jmap_cards SET refused = ?2 WHERE id = ?1 AND refused IS NOT ?2",
        params![card_id, reason],
    )? > 0)
}

/// The address book a contact made on this device goes to, with its name:
/// the account's default among those the user subscribed to and may add to.
pub fn new_contact_book(conn: &Connection, account_id: i64) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT b.id, b.name FROM jmap_address_books b
             JOIN jmap_contact_accounts a ON a.account_id = b.account_id
             WHERE b.account_id = ?1 AND a.available = 1 AND b.is_subscribed = 1
               AND b.may_write = 1
             ORDER BY b.is_default DESC, b.sort_order, b.id LIMIT 1",
            [account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Queues a contact made on this device for upload to the account's
/// default address book among those the user subscribed to and may add
/// to. Returns false when the account has none.
pub fn attach_new_contact(conn: &Connection, account_id: i64, entry_id: i64) -> Result<bool> {
    if conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards WHERE entry_id = ?1)",
        [entry_id],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    let Some((book, _)) = new_contact_book(conn, account_id)? else {
        return Ok(false);
    };
    let card: i64 = conn.query_row(
        "INSERT INTO jmap_cards (account_id, entry_id, dirty, revision) VALUES (?1, ?2, 1, 1)
         RETURNING id",
        params![account_id, entry_id],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO jmap_card_books (card_id, book_id) VALUES (?1, ?2)",
        params![card, book],
    )?;
    bump_entry_revision(conn, Some(entry_id))?;
    Ok(true)
}

/// The vCard of the server's version of a contact, without the changes that
/// wait to upload.
pub(super) fn server_version(conn: &Connection, entry: i64) -> Result<Option<String>> {
    let stored = conn
        .query_row(
            "SELECT c.card, c.dirty, e.document
             FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.entry_id = ?1 AND c.deleted = 0",
            [entry],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(match stored {
        Some((Some(_), false, document)) => Some(document),
        Some((Some(card), true, document)) => serde_json::from_str(&card)
            .ok()
            .and_then(|card| changes::shown(&card, &document).ok()),
        _ => None,
    })
}

/// Keeps `server`, the vCard of the server's version of a contact, beside
/// an edit of it for the user to choose. Returns false when no JMAP card
/// shows the entry.
pub(super) fn keep_server_version(conn: &Connection, entry: i64, server: &str) -> Result<bool> {
    let kept = conn.execute(
        "UPDATE jmap_cards SET conflict_card = card, conflict_document = ?2,
           conflict_deleted = 0, dirty = 1
         WHERE entry_id = ?1 AND deleted = 0 AND card IS NOT NULL",
        params![entry, server],
    )? > 0;
    if kept {
        bump_entry_revision(conn, Some(entry))?;
    }
    Ok(kept)
}

/// Keeps one version of a contact whose change conflicts with the server's
/// version. Keeping this device's uploads it over the server's next time,
/// as a new card when the server deleted it. Returns false when no JMAP
/// card shows the entry.
pub fn resolve_conflict(
    conn: &Connection,
    entry: i64,
    revision: i64,
    keep_local: bool,
) -> Result<bool> {
    let Some((card_id, actual, server, document, server_deleted, writable)) = conn
        .query_row(
            "SELECT c.id, e.revision, c.conflict_card, c.conflict_document, c.conflict_deleted,
                    a.available = 1 AND (c.conflict_deleted = 1 OR EXISTS (
                      SELECT 1 FROM jmap_card_books l
                      JOIN jmap_address_books b ON b.id = l.book_id
                      WHERE l.card_id = c.id AND b.may_write = 1))
             FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             JOIN jmap_contact_accounts a ON a.account_id = c.account_id
             WHERE c.entry_id = ?1",
            [entry],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(false);
    };
    if actual != revision {
        return Err(CoreError::Other(
            "Contact changed; reopen the conflict".into(),
        ));
    }
    if server.is_none() && !server_deleted {
        return Err(CoreError::Other(
            "Conflict has already been resolved".into(),
        ));
    }
    if keep_local {
        if !writable {
            return Err(CoreError::Other(
                "This address book is read-only or unavailable".into(),
            ));
        }
        conn.execute(
            "UPDATE jmap_cards SET
               remote_id = CASE WHEN conflict_deleted = 1 THEN NULL ELSE remote_id END,
               card = CASE WHEN conflict_deleted = 1 THEN NULL ELSE conflict_card END,
               conflict_card = NULL, conflict_document = NULL, conflict_deleted = 0,
               dirty = 1, revision = revision + 1, refused = NULL, last_error = NULL
             WHERE id = ?1",
            [card_id],
        )?;
        bump_entry_revision(conn, Some(entry))?;
        return Ok(true);
    }
    let Some(document) = document else {
        forget_card(conn, card_id, Some(entry))?;
        return Ok(true);
    };
    contact_entries::store(conn, Some(entry), &Card::parse(document)?)?;
    conn.execute(
        "UPDATE jmap_cards SET card = conflict_card, conflict_card = NULL,
           conflict_document = NULL, dirty = 0, deleted = 0, refused = NULL, last_error = NULL
         WHERE id = ?1",
        [card_id],
    )?;
    Ok(true)
}

/// Keeps the contacts of the account's cards on this device as local
/// contacts, as removing the account does, when the account moves to
/// another JMAP server or account, whose cards are other cards, or to
/// another protocol. One of those with a kept contact's UID links it
/// again. Whether the new server offers contacts is for its sync to find
/// out, while whether they sync on this device stays as the user set it.
pub fn keep_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    note_kept_contacts(conn, account_id)?;
    clear(conn, account_id)?;
    set_available(conn, account_id, false)?;
    Ok(())
}

/// Notes on the contacts of an account's JMAP cards, which stay on this
/// device when the account goes, the account they were kept from and their
/// revisions then, as `repo::carddav::note_kept_contacts` does for CardDAV
/// cards. Those whose deletion never reached the server go.
pub(super) fn note_kept_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    keep_unsynced(conn, account_id)?;
    conn.execute(
        "UPDATE contact_entries SET detached_from = (SELECT email FROM accounts WHERE id = ?1),
           detached_revision = revision
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1)",
        [account_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{repo::accounts, repo::contacts, testutil};
    use crate::models::ContactSync;
    use serde_json::json;

    fn card(uid: &str, name: &str) -> Card {
        Card::parse(format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{uid}@example.test\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    }

    fn book(remote_id: &str, name: &str, is_subscribed: bool) -> Book {
        Book {
            remote_id: remote_id.into(),
            name: name.into(),
            sort_order: 0,
            is_default: false,
            is_subscribed,
            may_write: true,
        }
    }

    fn books(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// An account with this id and address, like account 1 of the seed.
    fn add_account(conn: &Connection, id: i64, email: &str) {
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (?1,?2,'generic','password','me','h',993,'h',587,0,'jmap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            params![id, email],
        )
        .unwrap();
    }

    fn entry(conn: &Connection, account_id: i64, remote_id: &str) -> Option<i64> {
        conn.query_row(
            "SELECT entry_id FROM jmap_cards WHERE account_id = ?1 AND remote_id = ?2",
            params![account_id, remote_id],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
        .flatten()
    }

    #[test]
    fn cards_show_as_entries_of_their_account() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        add_account(&conn, 2, "other@test.dev");
        open(&conn, 1, "remote").unwrap();
        put_books(
            &conn,
            1,
            &[
                book("personal", "Personal", true),
                Book {
                    sort_order: 1,
                    ..book("work", "Work", true)
                },
            ],
        )
        .unwrap();
        let ada = card("ada", "Ada");
        assert!(
            put_card(
                &conn,
                1,
                "c1",
                "{}",
                &books(&["work", "personal"]),
                Ok(&ada)
            )
            .unwrap()
        );
        // The same card again changes nothing.
        assert!(
            !put_card(
                &conn,
                1,
                "c1",
                "{}",
                &books(&["work", "personal"]),
                Ok(&ada)
            )
            .unwrap()
        );
        let id = entry(&conn, 1, "c1").unwrap();
        let record = contacts::get_record(&conn, id).unwrap().unwrap();
        assert_eq!(
            record.details.source.as_deref(),
            Some("Personal, Work · me@test.dev")
        );
        assert!(!record.details.read_only);
        assert_eq!(record.details.sync, ContactSync::Synced);
        let accounts = conn
            .prepare("SELECT account_id FROM directory_accounts WHERE contact_id = ?1")
            .unwrap()
            .query_map([id], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(accounts, [1]);
        // In address books the user may not change, it is read-only.
        let read_only = |book: Book| Book {
            may_write: false,
            ..book
        };
        put_books(
            &conn,
            1,
            &[
                read_only(book("personal", "Personal", true)),
                read_only(Book {
                    sort_order: 1,
                    ..book("work", "Work", true)
                }),
            ],
        )
        .unwrap();
        let record = contacts::get_record(&conn, id).unwrap().unwrap();
        assert!(record.details.read_only);
        // A card that no longer converts keeps its entry's last good version.
        assert!(
            !put_card(
                &conn,
                1,
                "c1",
                "{}",
                &books(&["personal"]),
                Err("too large")
            )
            .unwrap()
        );
        let record = contacts::get_record(&conn, id).unwrap().unwrap();
        assert_eq!(record.name, "Ada");
        assert_eq!(record.details.sync, ContactSync::Failed("too large".into()));
        assert!(remove_card(&conn, 1, "c1").unwrap());
        assert!(contacts::get_record(&conn, id).unwrap().is_none());
        assert!(!remove_card(&conn, 1, "c1").unwrap());
    }

    fn pending(conn: &Connection) -> Vec<Upload> {
        pending_uploads(conn, 1, &[], 100, 1 << 20).unwrap()
    }

    fn rename(conn: &Connection, id: i64, name: &str) {
        let mut record = contacts::get_record(conn, id).unwrap().unwrap();
        record.name = name.into();
        contact_entries::save(conn, &record).unwrap();
    }

    fn state(conn: &Connection, id: i64) -> (String, ContactSync) {
        let record = contacts::get_record(conn, id).unwrap().unwrap();
        (record.name, record.details.sync)
    }

    #[test]
    fn changes_wait_until_the_server_takes_them() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let synced = |name: &str| r#"{"id":"c1"}"#.replace("c1", name);
        put_card(
            &conn,
            1,
            "c1",
            &synced("c1"),
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        let id = entry(&conn, 1, "c1").unwrap();
        assert!(pending(&conn).is_empty());
        rename(&conn, id, "Ada Lovelace");
        assert_eq!(state(&conn, id).1, ContactSync::Pending);
        let [upload] = &pending(&conn)[..] else {
            panic!("one change waits");
        };
        assert_eq!(
            (upload.remote_id.as_deref(), upload.deleted),
            (Some("c1"), false)
        );
        assert_eq!(vcard::parse(&upload.document).unwrap().name, "Ada Lovelace");
        // An edit made while the first went up waits for the next upload.
        rename(&conn, id, "Countess");
        uploaded(&conn, upload.id, upload.revision, "c1", &synced("c1")).unwrap();
        let [again] = &pending(&conn)[..] else {
            panic!("the later edit waits");
        };
        // The server refused it: that shows, and it goes again.
        assert!(refused(&conn, again.id, "too large").unwrap());
        assert!(!refused(&conn, again.id, "too large").unwrap());
        let record = contacts::get_record(&conn, id).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Failed("too large".into()));
        assert!(!record.details.read_only);
        let [again] = &pending(&conn)[..] else {
            panic!("a refused change goes again");
        };
        uploaded(&conn, again.id, again.revision, "c1", &synced("c1")).unwrap();
        assert!(pending(&conn).is_empty());
        assert_eq!(state(&conn, id), ("Countess".into(), ContactSync::Synced));
        // Uploads that wouldn't fit in a request wait for the next.
        put_card(
            &conn,
            1,
            "c2",
            &synced("c2"),
            &books(&["personal"]),
            Ok(&card("bob", "Bob")),
        )
        .unwrap();
        let bob = entry(&conn, 1, "c2").unwrap();
        rename(&conn, id, "Ada");
        rename(&conn, bob, "Robert");
        assert_eq!(pending(&conn).len(), 2);
        let first = pending_uploads(&conn, 1, &[], 100, 1).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(pending_uploads(&conn, 1, &[], 1, 1 << 20).unwrap().len(), 1);
        let rest = pending_uploads(&conn, 1, &[first[0].id], 100, 1 << 20).unwrap();
        assert_eq!(rest.len(), 1);
        assert_ne!(rest[0].id, first[0].id);
        // A deletion hides the contact until the server destroys the card.
        let revision = contacts::get_record(&conn, id)
            .unwrap()
            .unwrap()
            .details
            .revision;
        contact_entries::delete(&conn, id, revision).unwrap();
        let listed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM contact_directory WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(listed, 0);
        let deletion = pending(&conn)
            .into_iter()
            .find(|upload| upload.deleted)
            .unwrap();
        destroyed(&conn, deletion.id).unwrap();
        assert!(contacts::get_record(&conn, id).unwrap().is_none());
        assert_eq!(
            card_ids(&conn, 1).unwrap(),
            HashSet::from(["c2".to_owned()])
        );
    }

    #[test]
    fn new_contacts_go_to_an_address_book_the_user_may_add_to() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(
            &conn,
            1,
            &[Book {
                is_default: true,
                may_write: false,
                ..book("shared", "Shared", true)
            }],
        )
        .unwrap();
        let ada = contact_entries::store(&conn, None, &card("ada", "Ada")).unwrap();
        let destination = || contact_entries::destination(&conn, 1).unwrap();
        assert!(!attach_new_contact(&conn, 1, ada).unwrap());
        assert_eq!(destination(), None);
        put_books(
            &conn,
            1,
            &[
                Book {
                    sort_order: 1,
                    ..book("personal", "Personal", true)
                },
                Book {
                    sort_order: 2,
                    ..book("hidden", "Hidden", false)
                },
            ],
        )
        .unwrap();
        // The form for a new contact names the book it goes to.
        assert_eq!(destination().as_deref(), Some("Personal"));
        assert!(attach_new_contact(&conn, 1, ada).unwrap());
        assert!(attach_new_contact(&conn, 1, ada).unwrap());
        let record = contacts::get_record(&conn, ada).unwrap().unwrap();
        assert!(!record.details.read_only);
        assert_eq!(record.details.sync, ContactSync::Pending);
        let [upload] = &pending(&conn)[..] else {
            panic!("the new contact waits");
        };
        assert_eq!(
            (upload.remote_id.as_deref(), upload.card.as_deref()),
            (None, None)
        );
        assert!(is_new(&conn, 1, upload.id).unwrap());
        assert_eq!(
            creation_book(&conn, 1, upload.id).unwrap().as_deref(),
            Some("personal")
        );
        // Unsubscribed, it goes to another the user may add to.
        put_books(&conn, 1, &[book("personal", "Personal", false)]).unwrap();
        put_books(&conn, 1, &[book("hidden", "Hidden", true)]).unwrap();
        assert_eq!(
            creation_book(&conn, 1, upload.id).unwrap().as_deref(),
            Some("hidden")
        );
        assert_eq!(destination().as_deref(), Some("Hidden"));
        // Deleted before it went up, it just goes.
        let bob = contact_entries::store(&conn, None, &card("bob", "Bob")).unwrap();
        assert!(attach_new_contact(&conn, 1, bob).unwrap());
        let revision = contacts::get_record(&conn, bob)
            .unwrap()
            .unwrap()
            .details
            .revision;
        contact_entries::delete(&conn, bob, revision).unwrap();
        assert!(contacts::get_record(&conn, bob).unwrap().is_none());
        assert_eq!(pending(&conn).len(), 1);
        // Created, it shows the server's card.
        uploaded(&conn, upload.id, upload.revision, "c1", r#"{"id":"c1"}"#).unwrap();
        assert_eq!(entry(&conn, 1, "c1"), Some(ada));
        assert!(!is_new(&conn, 1, upload.id).unwrap());
        assert_eq!(state(&conn, ada), ("Ada".into(), ContactSync::Synced));
        // A card the server has already with a new contact's UID shows in
        // it, as when the answer to its creation got lost.
        let cyd = contact_entries::store(&conn, None, &card("cyd", "Cyd")).unwrap();
        assert!(attach_new_contact(&conn, 1, cyd).unwrap());
        assert!(
            !put_card(
                &conn,
                1,
                "c3",
                "{}",
                &books(&["hidden"]),
                Ok(&card("cyd", "Cyd"))
            )
            .unwrap()
        );
        assert_eq!(entry(&conn, 1, "c3"), Some(cyd));
        assert_eq!(state(&conn, cyd), ("Cyd".into(), ContactSync::Synced));
        assert!(pending(&conn).is_empty());
    }

    #[test]
    fn conflicts_wait_for_the_user_to_choose() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let put = |conn: &Connection, json: &str, name: &str| {
            put_card(
                conn,
                1,
                "c1",
                json,
                &books(&["personal"]),
                Ok(&card("ada", name)),
            )
            .unwrap()
        };
        put(&conn, r#"{"v":1}"#, "Ada");
        let id = entry(&conn, 1, "c1").unwrap();
        rename(&conn, id, "Ada Lovelace");
        // The server's version again changes nothing.
        assert!(!put(&conn, r#"{"v":1}"#, "Ada"));
        assert_eq!(state(&conn, id).1, ContactSync::Pending);
        // A version the change can't go to waits beside it.
        assert!(put(&conn, r#"{"v":2}"#, "Countess"));
        assert!(!put(&conn, r#"{"v":2}"#, "Countess"));
        assert_eq!(
            state(&conn, id),
            ("Ada Lovelace".into(), ContactSync::Conflict)
        );
        assert!(pending(&conn).is_empty());
        let revision = contacts::get_record(&conn, id)
            .unwrap()
            .unwrap()
            .details
            .revision;
        assert!(resolve_conflict(&conn, id, revision - 1, false).is_err());
        assert!(resolve_conflict(&conn, id, revision, false).unwrap());
        assert_eq!(state(&conn, id), ("Countess".into(), ContactSync::Synced));
        assert!(pending(&conn).is_empty());
        let revision = contacts::get_record(&conn, id)
            .unwrap()
            .unwrap()
            .details
            .revision;
        assert!(resolve_conflict(&conn, id, revision, false).is_err());
        // Deleted on the server, an edit waits for the user too, and kept,
        // it goes up as a new card.
        rename(&conn, id, "Ada");
        assert!(remove_card(&conn, 1, "c1").unwrap());
        assert!(!remove_card(&conn, 1, "c1").unwrap());
        assert_eq!(state(&conn, id), ("Ada".into(), ContactSync::Conflict));
        let revision = contacts::get_record(&conn, id)
            .unwrap()
            .unwrap()
            .details
            .revision;
        assert!(resolve_conflict(&conn, id, revision, true).unwrap());
        let [upload] = &pending(&conn)[..] else {
            panic!("the kept contact goes up again");
        };
        assert_eq!(
            (upload.remote_id.as_deref(), upload.card.as_deref()),
            (None, None)
        );
        assert_eq!(state(&conn, id), ("Ada".into(), ContactSync::Pending));
        // Deleted on both sides, it goes.
        uploaded(&conn, upload.id, upload.revision, "c2", "{}").unwrap();
        let revision = contacts::get_record(&conn, id)
            .unwrap()
            .unwrap()
            .details
            .revision;
        contact_entries::delete(&conn, id, revision).unwrap();
        assert!(remove_card(&conn, 1, "c2").unwrap());
        assert!(contacts::get_record(&conn, id).unwrap().is_none());
        assert!(pending(&conn).is_empty());
        // A contact no JMAP card shows is left to CardDAV.
        let local = contact_entries::store(&conn, None, &card("bob", "Bob")).unwrap();
        assert!(!resolve_conflict(&conn, local, 1, true).unwrap());
    }

    #[test]
    fn a_field_the_server_changed_too_waits_for_the_user_to_choose() {
        let served = |phone: &str, note: &str| {
            json!({
                "@type": "Card", "version": "1.0", "id": "c1", "uid": "ada",
                "addressBookIds": { "personal": true },
                "name": { "full": "Ada" },
                "phones": { "p1": { "@type": "Phone", "number": phone } },
                "notes": { "n1": { "@type": "Note", "note": note } },
            })
        };
        // An earlier edit of the notes may still wait to upload.
        for waiting in [false, true] {
            for keep_mine in [true, false] {
                let conn = testutil::conn();
                testutil::seed_account(&conn);
                open(&conn, 1, "remote").unwrap();
                put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
                let put = |phone: &str| {
                    let card = served(phone, "Old");
                    let shown = changes::shown(card.as_object().unwrap(), "").unwrap();
                    put_card(
                        &conn,
                        1,
                        "c1",
                        &card.to_string(),
                        &books(&["personal"]),
                        Ok(&Card::parse(shown).unwrap()),
                    )
                    .unwrap()
                };
                put("123");
                let id = entry(&conn, 1, "c1").unwrap();
                let form = || contact_entries::open(&conn, id).unwrap().unwrap();
                if waiting {
                    let mut noted = form();
                    noted.notes = "New".into();
                    contact_entries::save(&conn, &noted).unwrap();
                }
                let opened = form();
                assert!(put("456"));
                assert_ne!(form().details.sync, ContactSync::Conflict);
                let mut edited = opened.clone();
                edited.details.phones[0].value = "789".into();
                contact_entries::save_edit(&conn, &opened, &edited).unwrap();
                let saved = form();
                assert_eq!(saved.details.sync, ContactSync::Conflict);
                assert_eq!(saved.details.phones[0].value, "789");
                assert!(pending(&conn).is_empty());
                // The server's version again asks nothing new.
                assert!(!put("456"));
                assert!(resolve_conflict(&conn, id, saved.details.revision, keep_mine).unwrap());
                let kept = form();
                let expected = match (keep_mine, waiting) {
                    (true, true) => ("789", "New"),
                    (true, false) => ("789", "Old"),
                    (false, _) => ("456", "Old"),
                };
                assert_eq!((&*kept.details.phones[0].value, &*kept.notes), expected);
                assert_eq!(pending(&conn).len(), usize::from(keep_mine));
            }
        }
    }

    /// The form was open since before both changes on the server.
    #[test]
    fn a_newer_version_or_a_deletion_already_kept_stays() {
        for deleted in [false, true] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            open(&conn, 1, "remote").unwrap();
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
            let put = |phone: &str, note: &str| {
                let card = json!({
                    "@type": "Card", "version": "1.0", "id": "c1", "uid": "ada",
                    "addressBookIds": { "personal": true },
                    "name": { "full": "Ada" },
                    "phones": { "p1": { "@type": "Phone", "number": phone } },
                    "notes": { "n1": { "@type": "Note", "note": note } },
                });
                let shown = changes::shown(card.as_object().unwrap(), "").unwrap();
                put_card(
                    &conn,
                    1,
                    "c1",
                    &card.to_string(),
                    &books(&["personal"]),
                    Ok(&Card::parse(shown).unwrap()),
                )
                .unwrap()
            };
            put("123", "Old");
            let id = entry(&conn, 1, "c1").unwrap();
            let form = || contact_entries::open(&conn, id).unwrap();
            let mut noted = form().unwrap();
            noted.notes = "New".into();
            contact_entries::save(&conn, &noted).unwrap();
            let opened = form().unwrap();
            // Merged with the note that waits, then in conflict with it.
            put("456", "Old");
            assert_ne!(form().unwrap().details.sync, ContactSync::Conflict);
            if deleted {
                assert!(remove_card(&conn, 1, "c1").unwrap());
            } else {
                put("456", "Theirs");
            }
            assert_eq!(form().unwrap().details.sync, ContactSync::Conflict);
            let mut edited = opened.clone();
            edited.details.phones[0].value = "789".into();
            // Nothing is saved over it before the user chose.
            assert!(contact_entries::save_edit(&conn, &opened, &edited).is_err());
            let revision = form().unwrap().details.revision;
            assert!(resolve_conflict(&conn, id, revision, false).unwrap());
            let kept = form().map(|record| record.notes);
            assert_eq!(kept.as_deref(), (!deleted).then_some("Theirs"));
        }
    }

    /// The mailbox's address book is someone else's, and the right to change
    /// it may go while a contact of it is open.
    #[test]
    fn an_edit_in_a_shared_mailbox_needs_the_right_to_write() {
        for may_write in [true, false] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            testutil::share_account(&conn, 1);
            open(&conn, 1, "remote").unwrap();
            let share = |may_write: bool| {
                let team = Book {
                    may_write,
                    ..book("team", "Team", true)
                };
                put_books(&conn, 1, &[team]).unwrap();
            };
            share(true);
            let put = |phone: &str| {
                let card = json!({
                    "@type": "Card", "version": "1.0", "id": "c1", "uid": "ada",
                    "addressBookIds": { "team": true },
                    "name": { "full": "Ada" },
                    "phones": { "p1": { "@type": "Phone", "number": phone } },
                });
                let shown = changes::shown(card.as_object().unwrap(), "").unwrap();
                let card = card.to_string();
                let shown = Card::parse(shown).unwrap();
                put_card(&conn, 1, "c1", &card, &books(&["team"]), Ok(&shown)).unwrap();
            };
            put("123");
            let id = entry(&conn, 1, "c1").unwrap();
            let form = || contact_entries::open(&conn, id).unwrap().unwrap();
            let opened = form();
            put("456");
            share(may_write);
            let mut edited = opened.clone();
            edited.details.phones[0].value = "789".into();
            let saved = contact_entries::save_edit(&conn, &opened, &edited);
            assert_eq!(saved.is_ok(), may_write);
            // Without the right, nothing is left to choose or to upload.
            let (sync, phone) = if may_write {
                (ContactSync::Conflict, "789")
            } else {
                (ContactSync::Synced, "456")
            };
            let now = form();
            assert_eq!(now.details.sync, sync);
            assert_eq!(now.details.phones[0].value, phone);
            assert_eq!(now.details.read_only, !may_write);
            assert!(pending(&conn).is_empty());
        }
    }

    #[test]
    fn changes_that_never_uploaded_stay_when_another_sync_takes_over() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        for (remote_id, uid) in [("c1", "ada"), ("c2", "bob"), ("c3", "cyd")] {
            put_card(
                &conn,
                1,
                remote_id,
                "{}",
                &books(&["personal"]),
                Ok(&card(uid, uid)),
            )
            .unwrap();
        }
        let [ada, bob, cyd] = ["c1", "c2", "c3"].map(|id| entry(&conn, 1, id).unwrap());
        rename(&conn, bob, "Bob");
        let revision = contacts::get_record(&conn, cyd)
            .unwrap()
            .unwrap()
            .details
            .revision;
        contact_entries::delete(&conn, cyd, revision).unwrap();
        let dee = contact_entries::store(&conn, None, &card("dee", "Dee")).unwrap();
        assert!(attach_new_contact(&conn, 1, dee).unwrap());
        assert!(forget(&conn, 1).unwrap());
        assert!(contacts::get_record(&conn, ada).unwrap().is_none());
        assert!(contacts::get_record(&conn, cyd).unwrap().is_none());
        for kept in [bob, dee] {
            let record = contacts::get_record(&conn, kept).unwrap().unwrap();
            assert_eq!(record.details.sync, ContactSync::Detached);
        }
    }

    #[test]
    fn a_contact_kept_from_a_removed_account_shows_its_card_again() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let (ada, bob) = (card("ada", "Ada"), card("bob", "Bob"));
        put_card(&conn, 1, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        put_card(&conn, 1, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        put_card(
            &conn,
            1,
            "c3",
            "{}",
            &books(&["personal"]),
            Ok(&card("cyd", "Cyd")),
        )
        .unwrap();
        let (kept_ada, kept_bob, cyd) = (
            entry(&conn, 1, "c1").unwrap(),
            entry(&conn, 1, "c2").unwrap(),
            entry(&conn, 1, "c3").unwrap(),
        );
        // A deletion that never reached the server goes with the account.
        let revision = contacts::get_record(&conn, cyd)
            .unwrap()
            .unwrap()
            .details
            .revision;
        contact_entries::delete(&conn, cyd, revision).unwrap();
        accounts::delete(&conn, 1).unwrap();
        let record = contacts::get_record(&conn, kept_ada).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Local);
        assert!(contacts::get_record(&conn, cyd).unwrap().is_none());
        // Changed on this device while the account was gone.
        contact_entries::store(&conn, Some(kept_bob), &card("bob", "Robert")).unwrap();
        // The account comes back under another id. One that didn't change
        // here takes the server's version, which did meanwhile.
        add_account(&conn, 3, "me@test.dev");
        open(&conn, 3, "remote").unwrap();
        put_books(&conn, 3, &[book("personal", "Personal", true)]).unwrap();
        let renamed = card("ada", "Ada King");
        put_card(&conn, 3, "c1", "{}", &books(&["personal"]), Ok(&renamed)).unwrap();
        put_card(&conn, 3, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        assert_eq!(entry(&conn, 3, "c1"), Some(kept_ada));
        let record = contacts::get_record(&conn, kept_ada).unwrap().unwrap();
        assert_eq!(
            (record.name.as_str(), record.details.sync),
            ("Ada King", ContactSync::Synced)
        );
        // One changed meanwhile waits beside the card for the user to choose.
        assert_eq!(entry(&conn, 3, "c2"), Some(kept_bob));
        let record = contacts::get_record(&conn, kept_bob).unwrap().unwrap();
        assert_eq!(
            (record.name.as_str(), record.details.sync),
            ("Robert", ContactSync::Conflict)
        );
    }

    #[test]
    fn a_kept_contact_read_again_takes_the_servers_version() {
        // (whether its note was read with the stray "r", edited here since)
        for (stray, edited) in [(false, false), (true, false), (true, true)] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            open(&conn, 1, "remote").unwrap();
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
            let with_note = |name: &str| {
                Card::parse(format!(
                    "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:{name}\r\n\
                     NOTE:Code\\r\\nRing\r\nEND:VCARD\r\n"
                ))
                .unwrap()
            };
            let personal = books(&["personal"]);
            put_card(&conn, 1, "c1", "{}", &personal, Ok(&with_note("Ada"))).unwrap();
            let ada = entry(&conn, 1, "c1").unwrap();
            accounts::delete(&conn, 1).unwrap();
            if edited {
                let mut record = contacts::get_record(&conn, ada).unwrap().unwrap();
                record.name = "Ada Byron".into();
                contact_entries::save(&conn, &record).unwrap();
            }
            if stray {
                conn.execute(
                    "UPDATE contact_entries SET notes = ?2 WHERE id = ?1",
                    params![ada, "Coder\nRing"],
                )
                .unwrap();
            }
            contact_entries::read_again_with_kept(&conn).unwrap();
            add_account(&conn, 3, "me@test.dev");
            open(&conn, 3, "remote").unwrap();
            put_books(&conn, 3, &[book("personal", "Personal", true)]).unwrap();
            put_card(&conn, 3, "c1", "{}", &personal, Ok(&with_note("Ada King"))).unwrap();
            let record = contacts::get_record(&conn, ada).unwrap().unwrap();
            let expected = if edited {
                ("Ada Byron", ContactSync::Conflict)
            } else {
                ("Ada King", ContactSync::Synced)
            };
            assert_eq!(
                (record.name.as_str(), record.details.sync),
                expected,
                "stray {stray}, edited {edited}"
            );
        }
    }

    /// Has the account `me@test.dev` read its mail from the JMAP server at
    /// `url`.
    fn move_server(conn: &Connection, url: &str) {
        let account = accounts::NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: crate::models::Provider::Generic,
            auth_kind: crate::models::AuthKind::Password,
            mail_protocol: crate::models::MailProtocol::Jmap,
            username: "me",
            jmap_url: url,
            jmap_account_id: Some("remote"),
            ews_url: "",
            incoming_host: "",
            incoming_port: 993,
            smtp_host: "",
            smtp_port: 465,
        };
        accounts::update_password(conn, 1, &account).unwrap();
    }

    #[test]
    fn contacts_stay_on_this_device_when_the_account_moves_server() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        move_server(&conn, "https://old.test.dev");
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let ada = card("ada", "Ada");
        put_card(&conn, 1, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        let kept = entry(&conn, 1, "c1").unwrap();
        // The new server's cards are other cards, so its sync starts over,
        // and finds out whether that server offers contacts.
        move_server(&conn, "https://new.test.dev");
        assert!(card_ids(&conn, 1).unwrap().is_empty());
        assert!(known_books(&conn, 1).unwrap().is_empty());
        assert!(offered(&conn).unwrap().is_empty());
        let record = contacts::get_record(&conn, kept).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Local);
        // The same card there links the contact again.
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        put_card(&conn, 1, "n1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        assert_eq!(entry(&conn, 1, "n1"), Some(kept));
    }

    #[test]
    fn a_shared_mailboxs_contacts_go_when_its_account_moves_server() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        move_server(&conn, "https://old.test.dev");
        add_account(&conn, 2, "team@test.dev");
        conn.execute(
            "UPDATE accounts SET settings_json = json_set(settings_json,
                 '$.connection.oauthLoginEmail', 'me@test.dev') WHERE id = 2",
            [],
        )
        .unwrap();
        open(&conn, 2, "remote").unwrap();
        put_books(&conn, 2, &[book("team", "Team", true)]).unwrap();
        for (id, uid) in [("c1", "ada"), ("c2", "bob")] {
            put_card(&conn, 2, id, "{}", &books(&["team"]), Ok(&card(uid, uid))).unwrap();
        }
        let (ada, bob) = (
            entry(&conn, 2, "c1").unwrap(),
            entry(&conn, 2, "c2").unwrap(),
        );
        // A change that never reached the server is all there is of it.
        rename(&conn, bob, "Robert");
        // The same server, signed in to again, still has them.
        move_server(&conn, "https://old.test.dev");
        assert!(contacts::get_record(&conn, ada).unwrap().is_some());
        move_server(&conn, "https://new.test.dev");
        assert!(offered(&conn).unwrap().is_empty());
        assert!(contacts::get_record(&conn, ada).unwrap().is_none());
        let record = contacts::get_record(&conn, bob).unwrap().unwrap();
        assert_eq!(
            (record.name.as_str(), record.details.sync),
            ("Robert", ContactSync::Detached)
        );
    }

    #[test]
    fn cards_follow_the_address_books_the_user_subscribed_to() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        let changed = |arrived: &[&str]| BooksPut {
            changed: true,
            arrived: arrived.iter().map(|id| (*id).to_owned()).collect(),
        };
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap(),
            changed(&["personal"])
        );
        // The same address book again changes nothing.
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap(),
            BooksPut::default()
        );
        // The card names an address book the next changes bring.
        let json = r#"{"addressBookIds":{"personal":true,"later":true}}"#;
        put_card(
            &conn,
            1,
            "c1",
            json,
            &books(&["personal", "later"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        let links = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM jmap_card_books", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(links(&conn), 1);
        assert_eq!(
            put_books(&conn, 1, &[book("later", "Later", false)]).unwrap(),
            changed(&[])
        );
        relink_cards(&conn, 1).unwrap();
        assert_eq!(links(&conn), 2);
        assert!(!remove_unsubscribed(&conn, 1).unwrap());
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", false)]).unwrap(),
            changed(&[])
        );
        assert!(remove_unsubscribed(&conn, 1).unwrap());
        assert_eq!(entry(&conn, 1, "c1"), None);
        assert!(card_ids(&conn, 1).unwrap().is_empty());
        // One the user subscribes to again comes back.
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap(),
            changed(&["personal"])
        );
        assert_eq!(
            subscribed_books(&conn, 1).unwrap(),
            HashSet::from(["personal".to_owned()])
        );
        assert_eq!(known_books(&conn, 1).unwrap().len(), 2);
        assert!(remove_books(&conn, 1, &books(&["personal"]), true).unwrap());
        assert!(!remove_books(&conn, 1, &books(&["personal"]), true).unwrap());
        assert_eq!(
            known_books(&conn, 1).unwrap(),
            HashSet::from(["personal".to_owned()])
        );
    }

    #[test]
    fn another_remote_account_or_carddav_starts_over() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        set_card_state(&conn, 1, Some("s1")).unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        put_card(
            &conn,
            1,
            "c1",
            "{}",
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        let ada = entry(&conn, 1, "c1").unwrap();
        assert_eq!(
            open(&conn, 1, "remote").unwrap().card_state.as_deref(),
            Some("s1")
        );
        let other = open(&conn, 1, "elsewhere").unwrap();
        assert_eq!((other.book_state, other.card_state), (None, None));
        assert!(contacts::get_record(&conn, ada).unwrap().is_none());
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        put_card(
            &conn,
            1,
            "c1",
            "{}",
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        set_card_state(&conn, 1, Some("s2")).unwrap();
        assert!(forget(&conn, 1).unwrap());
        assert!(!forget(&conn, 1).unwrap());
        // The account stays, so its settings show that the server offers
        // contacts.
        let kept = account(&conn, 1).unwrap().unwrap();
        assert_eq!(
            (kept.remote_account_id.as_str(), kept.card_state),
            ("elsewhere", None)
        );
        assert!(known_books(&conn, 1).unwrap().is_empty());
    }

    #[test]
    fn the_switch_stays_as_the_user_set_it() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        assert!(offered(&conn).unwrap().is_empty());
        assert!(!set_enabled(&conn, 1, false).unwrap());
        assert!(open(&conn, 1, "remote").unwrap().enabled);
        assert!(set_enabled(&conn, 1, false).unwrap());
        let off = JmapContacts {
            account_id: 1,
            enabled: false,
            last_error: None,
        };
        assert_eq!(offered(&conn).unwrap(), std::slice::from_ref(&off));
        // Another remote account, or another server, keeps it. Whether that
        // server offers contacts is for its sync to find out.
        assert!(!open(&conn, 1, "elsewhere").unwrap().enabled);
        keep_contacts(&conn, 1).unwrap();
        assert!(offered(&conn).unwrap().is_empty());
        assert!(!open(&conn, 1, "elsewhere").unwrap().enabled);
        finish(&conn, 1, Some("server down"), 5).unwrap();
        assert_eq!(
            offered(&conn).unwrap(),
            [JmapContacts {
                last_error: Some("server down".into()),
                ..off
            }]
        );
        // Starting over, as when CardDAV takes over, drops the error, and
        // so does turning the switch.
        assert!(!forget(&conn, 1).unwrap());
        assert_eq!(offered(&conn).unwrap(), std::slice::from_ref(&off));
        finish(&conn, 1, Some("server down"), 6).unwrap();
        assert!(set_enabled(&conn, 1, true).unwrap());
        assert_eq!(
            offered(&conn).unwrap(),
            [JmapContacts {
                enabled: true,
                ..off
            }]
        );
        // A server that stops offering contacts doesn't offer the switch.
        assert!(set_available(&conn, 1, false).unwrap());
        assert!(offered(&conn).unwrap().is_empty());
    }
}
