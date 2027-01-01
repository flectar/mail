//! Contacts of JMAP accounts (RFC 9610) as this device keeps them: the
//! accounts on the server that hold them, which are the user's own and those
//! of whoever shares address books with them (see migration 129), their
//! address books, and their cards with the entries that show them (see
//! migrations 95 and 96). A change of an entry waits in its card until it
//! uploads, as with CardDAV (see repo::carddav).

use super::{accounts, caldav, contact_entries};
use crate::caldav::discovery::belongs_to;
use crate::carddav::vcard::{self, Card};
use crate::error::{CoreError, Result};
use crate::jmap::others::Sharer;
use crate::jscontact::changes;
use crate::models::{ContactSharer, JmapContacts, ShareOwner};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::HashSet;

/// An account on a JMAP server that holds contacts for an account here, and
/// how far their sync got: the states of its address books and of its cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactAccount {
    pub id: i64,
    /// The account here.
    pub account_id: i64,
    /// Whose contacts they are, when someone else shares them with the
    /// account.
    pub owner: Option<ShareOwner>,
    pub remote_account_id: String,
    /// What the server calls the account of someone else, which a shared
    /// mailbox's own is too.
    pub remote_name: Option<String>,
    pub book_state: Option<String>,
    pub card_state: Option<String>,
    /// Whether they sync on this device, as the switch in the account's
    /// settings says.
    pub enabled: bool,
}

impl ContactAccount {
    /// Whoever shares its contacts, if they are someone else's.
    pub fn sharer(&self) -> Option<Sharer> {
        Some(Sharer {
            remote_account_id: self.remote_account_id.clone(),
            owner: self.owner.clone()?,
        })
    }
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

macro_rules! contact_account_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, account_id, owner_name, owner_address, remote_account_id, remote_name, ",
            "book_state, card_state, enabled FROM jmap_contact_accounts WHERE ",
            $tail
        )
    };
}

fn contact_account_row(row: &rusqlite::Row) -> rusqlite::Result<ContactAccount> {
    Ok(ContactAccount {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        owner: caldav::owner_of(row)?,
        remote_account_id: row.get("remote_account_id")?,
        remote_name: row.get("remote_name")?,
        book_state: row.get("book_state")?,
        card_state: row.get("card_state")?,
        enabled: row.get("enabled")?,
    })
}

/// Where the account's own contacts are, if this device keeps them.
pub fn of_account(conn: &Connection, account_id: i64) -> Result<Option<ContactAccount>> {
    Ok(conn
        .query_row(
            contact_account_select!("account_id = ?1 AND owner_name IS NULL"),
            [account_id],
            contact_account_row,
        )
        .optional()?)
}

pub fn get(conn: &Connection, contact_account_id: i64) -> Result<Option<ContactAccount>> {
    Ok(conn
        .query_row(
            contact_account_select!("id = ?1"),
            [contact_account_id],
            contact_account_row,
        )
        .optional()?)
}

/// Where the contacts are that others share with the account, whose
/// mailboxes aren't open here, by their owners' names.
pub fn others(conn: &Connection, account_id: i64) -> Result<Vec<ContactAccount>> {
    let mut statement = conn.prepare(contact_account_select!(
        "account_id = ?1 AND owner_name IS NOT NULL ORDER BY owner_name COLLATE NOCASE, id"
    ))?;
    let others = statement
        .query_map([account_id], contact_account_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(others)
}

/// Where the contacts are that the owner of the account `remote_account_id`
/// on the account's server shares with it, if they sync here so.
pub fn other(
    conn: &Connection,
    account_id: i64,
    remote_account_id: &str,
) -> Result<Option<ContactAccount>> {
    Ok(conn
        .query_row(
            contact_account_select!(
                "account_id = ?1 AND remote_account_id = ?2 AND owner_name IS NOT NULL"
            ),
            params![account_id, remote_account_id],
            contact_account_row,
        )
        .optional()?)
}

/// What the accounts here have of the contacts that the owner of the account
/// `remote_account_id` on the server of `account_id` shares with them.
fn others_to(
    conn: &Connection,
    account_id: i64,
    remote_account_id: &str,
) -> Result<Vec<ContactAccount>> {
    let mut statement = conn.prepare(contact_account_select!(
        "remote_account_id = ?1 AND owner_name IS NOT NULL ORDER BY id"
    ))?;
    let others = statement
        .query_map([remote_account_id], contact_account_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut found = Vec::new();
    for theirs in others {
        if on_one_server(conn, theirs.account_id, account_id)? {
            found.push(theirs);
        }
    }
    Ok(found)
}

/// Whether two accounts here read their mail from one JMAP server.
fn on_one_server(conn: &Connection, a: i64, b: i64) -> Result<bool> {
    let url =
        |id| Ok::<_, CoreError>(accounts::get_config(conn, id)?.map(|account| account.jmap_url));
    Ok(a == b
        || url(a)?
            .zip(url(b)?)
            .is_some_and(|(a, b)| crate::same_origin(&a, &b)))
}

/// The accounts on the account's server whose contacts come with another one
/// here: with the user's own one there, or with a shared mailbox. Also while
/// those are off, or sync over CardDAV instead.
pub fn present(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    let own = conn
        .prepare(contact_account_select!(
            "account_id <> ?1 AND owner_name IS NULL AND available = 1"
        ))?
        .query_map([account_id], contact_account_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut present = HashSet::new();
    for theirs in own {
        if on_one_server(conn, theirs.account_id, account_id)? {
            present.insert(theirs.remote_account_id);
        }
    }
    Ok(present)
}

/// The account of someone who shares contacts with an account here, and what
/// their server calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharersAccount {
    pub sharer: Sharer,
    pub remote_name: Option<String>,
}

/// Has the contacts of `sharers`, and of no others, sync beside the
/// account's own, and while those do. What this device had of anyone else's
/// goes, as they stopped sharing them or the user turned them all off (see
/// [`remove_other`]). Returns whether anything changed.
pub fn keep_others(conn: &Connection, account_id: i64, sharers: &[SharersAccount]) -> Result<bool> {
    let Some(own) = of_account(conn, account_id)? else {
        return Ok(false);
    };
    let mut changed = false;
    let mut kept = HashSet::new();
    for theirs in others(conn, account_id)? {
        let found = sharers
            .iter()
            .find(|found| found.sharer.remote_account_id == theirs.remote_account_id);
        let Some(SharersAccount {
            sharer,
            remote_name,
        }) = found
        else {
            remove_other(conn, theirs.id)?;
            changed = true;
            continue;
        };
        if theirs.owner.as_ref() != Some(&sharer.owner) || theirs.remote_name != *remote_name {
            conn.execute(
                "UPDATE jmap_contact_accounts
                 SET owner_name = ?2, owner_address = ?3, remote_name = ?4
                 WHERE id = ?1",
                params![
                    theirs.id,
                    sharer.owner.name,
                    sharer.owner.address,
                    remote_name
                ],
            )?;
            changed = true;
        }
        kept.insert(theirs.remote_account_id);
    }
    for sharer in sharers {
        let remote = &sharer.sharer.remote_account_id;
        if *remote == own.remote_account_id || !kept.insert(remote.clone()) {
            continue;
        }
        add_other(conn, &own, sharer)?;
        changed = true;
    }
    Ok(changed)
}

/// Has the contacts of `theirs` sync beside `own`, the account's own, and
/// while those do.
fn add_other(conn: &Connection, own: &ContactAccount, theirs: &SharersAccount) -> Result<()> {
    let Sharer {
        remote_account_id,
        owner,
    } = &theirs.sharer;
    conn.execute(
        "INSERT INTO jmap_contact_accounts
           (account_id, remote_account_id, enabled, owner_name, owner_address, remote_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            own.account_id,
            remote_account_id,
            own.enabled,
            owner.name,
            owner.address,
            theirs.remote_name,
        ],
    )?;
    Ok(())
}

/// Has the contacts of `theirs` sync, or no longer, after the user changed
/// one of their address books here: they turned on the first or turned off
/// the last. Returns whether that changed anything. It counts as a change of
/// others' address books either way (see [`others_changed`]).
pub fn keep_other(
    conn: &Connection,
    account_id: i64,
    theirs: &SharersAccount,
    syncs: bool,
) -> Result<bool> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET others_changed = others_changed + 1
         WHERE account_id = ?1 AND owner_name IS NULL",
        [account_id],
    )?;
    match other(conn, account_id, &theirs.sharer.remote_account_id)? {
        Some(kept) if !syncs => remove_other(conn, kept.id)?,
        None if syncs => {
            let Some(own) = of_account(conn, account_id)? else {
                return Ok(false);
            };
            add_other(conn, &own, theirs)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// How often the user changed address books that others share with the
/// account, here on this device.
pub fn others_changed(conn: &Connection, account_id: i64) -> Result<i64> {
    let count: Option<i64> = conn
        .query_row(
            "SELECT others_changed FROM jmap_contact_accounts
             WHERE account_id = ?1 AND owner_name IS NULL",
            [account_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(count.unwrap_or_default())
}

/// Forgets what someone else shares with an account, but for changes that
/// never reached the server (see [`forget_contacts`]), and with it what a
/// switch from CardDAV kept that their cards have yet to take over.
pub fn remove_other(conn: &Connection, contact_account_id: i64) -> Result<()> {
    if let Some(theirs) = get(conn, contact_account_id)? {
        drop_left_over(conn, theirs.account_id, theirs.remote_name.as_deref())?;
    }
    forget_other(conn, contact_account_id)
}

fn forget_other(conn: &Connection, contact_account_id: i64) -> Result<()> {
    forget_contacts(conn, contact_account_id)?;
    conn.execute(
        "DELETE FROM jmap_contact_accounts WHERE id = ?1 AND owner_name IS NOT NULL",
        [contact_account_id],
    )?;
    Ok(())
}

/// Forgets what everyone else shares with the account. What a switch from
/// CardDAV kept stays, for CardDAV or their cards to take over later. Returns
/// whether anyone did.
fn forget_others(conn: &Connection, account_id: i64) -> Result<bool> {
    let others = others(conn, account_id)?;
    for theirs in &others {
        forget_other(conn, theirs.id)?;
    }
    Ok(!others.is_empty())
}

/// Everyone who shares contacts with an account here, by the accounts, then
/// by name, and how many of theirs are here, but for those deleted here.
pub(super) fn sharers(conn: &Connection) -> Result<Vec<ContactSharer>> {
    let mut statement = conn.prepare(
        "SELECT a.id, a.account_id, a.owner_name, a.owner_address,
                (SELECT count(*) FROM jmap_cards c
                 WHERE c.contact_account_id = a.id AND c.entry_id IS NOT NULL
                   AND (c.deleted = 0 OR c.conflict_card IS NOT NULL OR c.conflict_deleted = 1))
         FROM jmap_contact_accounts a WHERE a.owner_name IS NOT NULL
         ORDER BY a.account_id, a.owner_name COLLATE NOCASE, a.id",
    )?;
    let sharers = statement
        .query_map([], |row| {
            Ok(ContactSharer {
                id: row.get(0)?,
                account_id: row.get(1)?,
                owner: ShareOwner {
                    name: row.get(2)?,
                    address: row.get(3)?,
                },
                count: row.get::<_, i64>(4)?.max(0) as usize,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(sharers)
}

/// Records that the server offers the account's contacts in
/// `remote_account_id`, and where they are, so that this device keeps
/// them or goes on keeping them. The cards of another remote account are
/// other cards, so a new one starts over without them. What was here of
/// those in it as someone else's is the account's from then on, as when the
/// mailbox of whoever shares them opens here (see [`take_over`]).
pub fn open(conn: &Connection, account_id: i64, remote_account_id: &str) -> Result<ContactAccount> {
    let current = of_account(conn, account_id)?;
    if let Some(current) = &current
        && current.remote_account_id == remote_account_id
    {
        let back = conn.execute(
            "UPDATE jmap_contact_accounts SET available = 1 WHERE id = ?1 AND available = 0",
            [current.id],
        )? > 0;
        if back {
            // Meanwhile another account may have got them as someone else's.
            for theirs in others_to(conn, account_id, remote_account_id)? {
                remove_other(conn, theirs.id)?;
            }
        }
        return Ok(current.clone());
    }
    if let Some(current) = &current {
        forget_contacts(conn, current.id)?;
    }
    if !take_over(conn, account_id, current.as_ref(), remote_account_id)? {
        match &current {
            Some(current) => conn.execute(
                "UPDATE jmap_contact_accounts SET remote_account_id = ?2, available = 1
                 WHERE id = ?1",
                params![current.id, remote_account_id],
            )?,
            None => conn.execute(
                "INSERT INTO jmap_contact_accounts (account_id, remote_account_id)
                 VALUES (?1, ?2)",
                params![account_id, remote_account_id],
            )?,
        };
    }
    of_account(conn, account_id)?
        .ok_or_else(|| CoreError::NotFound(format!("contacts of account {account_id}")))
}

/// Records what the server calls the account of a shared mailbox, whose
/// contacts are someone else's.
pub fn set_remote_name(conn: &Connection, contact_account_id: i64, name: &str) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET remote_name = ?2
         WHERE id = ?1 AND remote_name IS NOT ?2",
        params![contact_account_id, name],
    )?;
    Ok(())
}

/// Makes the contacts that an account here got as someone else's, from the
/// account `remote_account_id` on the server of `account_id`, that account's
/// own, in place of `current`, so that they keep what this device alone has
/// of them, such as favorites and changes to upload. Their address books and
/// cards are listed again, as the account may see others there, and take over
/// what a switch from CardDAV kept of them. What further accounts here got of
/// them goes. Returns whether any did.
fn take_over(
    conn: &Connection,
    account_id: i64,
    current: Option<&ContactAccount>,
    remote_account_id: &str,
) -> Result<bool> {
    let found = others_to(conn, account_id, remote_account_id)?;
    let Some((theirs, further)) = found.split_first() else {
        return Ok(false);
    };
    for further in further {
        forget_other(conn, further.id)?;
    }
    let shared = accounts::is_shared(conn, account_id)?;
    let owner = theirs.remote_name.as_deref();
    if let Some(owner) = owner.filter(|_| !shared) {
        // They are the user's own from now on, and so is what was kept.
        for url in kept_addresses(conn, account_id, owner)? {
            conn.execute(
                "UPDATE contact_entries
                 SET detached_from = (SELECT email FROM accounts WHERE id = ?1)
                 WHERE detached_from = ?2",
                params![account_id, url],
            )?;
        }
    }
    if let Some(current) = current {
        conn.execute(
            "DELETE FROM jmap_contact_accounts WHERE id = ?1",
            [current.id],
        )?;
    }
    conn.execute(
        "UPDATE jmap_contact_accounts
         SET account_id = ?2, enabled = ?3, owner_name = NULL, owner_address = NULL,
           remote_name = ?4, book_state = NULL, card_state = NULL, last_error = NULL
         WHERE id = ?1",
        params![
            theirs.id,
            account_id,
            current.is_none_or(|current| current.enabled),
            owner.filter(|_| shared)
        ],
    )?;
    Ok(true)
}

/// Forgets an account's JMAP contacts with the entries that showed them, and
/// so those that others share with it, but for changes that never reached the
/// server (see [`forget_contacts`]). With those of a shared mailbox goes what
/// a switch from CardDAV kept of them, as with [`remove_other`]. Returns
/// whether it had any.
pub fn forget(conn: &Connection, account_id: i64) -> Result<bool> {
    let owner = of_account(conn, account_id)?.and_then(|own| own.remote_name);
    let left = drop_left_over(conn, account_id, owner.as_deref())?;
    Ok(leave(conn, account_id)? || left)
}

/// Forgets them as [`forget`] does, and leaves what a switch kept to whatever
/// syncs it next.
fn leave(conn: &Connection, account_id: i64) -> Result<bool> {
    let had_others = forget_others(conn, account_id)?;
    Ok(match of_account(conn, account_id)? {
        Some(own) => forget_contacts(conn, own.id)? || had_others,
        None => had_others,
    })
}

/// Whom a contact of the [`ContactAccount`] `?1` is kept from on this device,
/// in SQL: whoever shares it, by what the server calls their account, or else
/// the account, by its address.
const KEPT_FROM: &str = "(SELECT COALESCE(c.remote_name, a.email)
  FROM jmap_contact_accounts c JOIN accounts a ON a.id = c.account_id WHERE c.id = ?1)";

/// Forgets the contacts of one [`ContactAccount`] with the entries that
/// showed them. Changes that never reached the server stay on this device, in
/// contacts kept from the account, or from whoever shares them, that the same
/// card links again. Returns whether it had any.
fn forget_contacts(conn: &Connection, contact_account_id: i64) -> Result<bool> {
    // Deleting an entry deletes its card, so this looks first.
    let had: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards WHERE contact_account_id = ?1)",
        [contact_account_id],
        |row| row.get(0),
    )?;
    keep_unsynced(conn, contact_account_id)?;
    conn.execute(
        &format!(
            "UPDATE contact_entries SET detached_from = {KEPT_FROM}, detached_revision = revision
             WHERE id IN (SELECT entry_id FROM jmap_cards
                          WHERE contact_account_id = ?1 AND dirty = 1)"
        ),
        [contact_account_id],
    )?;
    conn.execute(
        "DELETE FROM contact_entries
         WHERE id IN (SELECT entry_id FROM jmap_cards
                      WHERE contact_account_id = ?1 AND dirty = 0)",
        [contact_account_id],
    )?;
    clear(conn, contact_account_id)?;
    Ok(had)
}

/// Drops the cards of a [`ContactAccount`], whose entries the caller has
/// dealt with, and its address books, so that their sync starts over, and
/// the error of the last one. Its row stays, with whether the server offers
/// contacts and whether they sync on this device.
fn clear(conn: &Connection, contact_account_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM jmap_cards WHERE contact_account_id = ?1",
        [contact_account_id],
    )?;
    conn.execute(
        "DELETE FROM jmap_address_books WHERE contact_account_id = ?1",
        [contact_account_id],
    )?;
    conn.execute(
        "UPDATE jmap_contact_accounts
         SET book_state = NULL, card_state = NULL, last_error = NULL
         WHERE id = ?1",
        [contact_account_id],
    )?;
    Ok(())
}

/// Turns the account's contacts, and those that others share with it, on or
/// off on this device. Off, they stay as they are and changes made here
/// wait. Either way, why their last sync failed no longer says how they
/// sync. Returns false when the server never offered them.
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
          WHERE account_id = ?1 AND owner_name IS NULL AND available = 1)",
        [account_id],
        |row| row.get(0),
    )?)
}

/// The accounts whose servers offer contacts, and whether they sync on
/// this device. Why the last sync failed is about those that others share
/// with the account when its own synced.
pub fn offered(conn: &Connection) -> Result<Vec<JmapContacts>> {
    Ok(conn
        .prepare(
            "SELECT account_id, enabled,
                    COALESCE(last_error,
                      (SELECT o.last_error FROM jmap_contact_accounts o
                       WHERE o.account_id = c.account_id AND o.owner_name IS NOT NULL
                         AND o.last_error IS NOT NULL
                       ORDER BY o.owner_name COLLATE NOCASE, o.id LIMIT 1))
             FROM jmap_contact_accounts c
             WHERE owner_name IS NULL AND available = 1 ORDER BY account_id",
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

/// The accounts whose contacts this device keeps over JMAP, or may again,
/// each with the address of its server.
pub fn servers(conn: &Connection) -> Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare(
        "SELECT a.id, a.jmap_url FROM accounts a
         JOIN jmap_contact_accounts c ON c.account_id = a.id AND c.owner_name IS NULL
         ORDER BY a.id",
    )?;
    let servers = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(servers)
}

/// Drops the entries whose deletion never reached the server, and marks the
/// others whose changes didn't, as the contacts of a [`ContactAccount`]
/// leave its sync.
fn keep_unsynced(conn: &Connection, contact_account_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM contact_entries
         WHERE id IN (SELECT entry_id FROM jmap_cards
                      WHERE contact_account_id = ?1 AND deleted = 1)",
        [contact_account_id],
    )?;
    conn.execute(
        "UPDATE contact_entries SET detached_unsynced = 1
         WHERE id IN (SELECT entry_id FROM jmap_cards
                      WHERE contact_account_id = ?1 AND dirty = 1)",
        [contact_account_id],
    )?;
    Ok(())
}

/// Records that the server stopped offering the account's own contacts,
/// whose entries stay, unavailable, or offers them again. Those that others
/// share with it sync beside them, so without them they go. Returns whether
/// that changed.
pub fn set_available(conn: &Connection, account_id: i64, available: bool) -> Result<bool> {
    let had_others = !available && forget_others(conn, account_id)?;
    Ok(conn.execute(
        "UPDATE jmap_contact_accounts SET available = ?2
         WHERE account_id = ?1 AND owner_name IS NULL AND available <> ?2",
        params![account_id, available],
    )? > 0
        || had_others)
}

pub fn set_book_state(conn: &Connection, contact_account_id: i64, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET book_state = ?2 WHERE id = ?1",
        params![contact_account_id, state],
    )?;
    Ok(())
}

/// Records how far the cards of a [`ContactAccount`] are synced, `None` to
/// list them in full next time.
pub fn set_card_state(
    conn: &Connection,
    contact_account_id: i64,
    state: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET card_state = ?2 WHERE id = ?1",
        params![contact_account_id, state],
    )?;
    Ok(())
}

/// Has the next sync of the account's contacts, and of those others share
/// with it, list the address books and their cards again, as someone else
/// signs in to its server, who may see others there.
pub fn list_again(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE jmap_contact_accounts SET book_state = NULL, card_state = NULL
         WHERE account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// Records the outcome of a sync of a [`ContactAccount`]: when it finished,
/// or why it failed. Returns whether that is another reason than last time,
/// or there is none any more.
pub fn finish(
    conn: &Connection,
    contact_account_id: i64,
    error: Option<&str>,
    at: i64,
) -> Result<bool> {
    if error.is_none() {
        conn.execute(
            "UPDATE jmap_contact_accounts SET last_synced_at = ?2 WHERE id = ?1",
            params![contact_account_id, at],
        )?;
    }
    Ok(conn.execute(
        "UPDATE jmap_contact_accounts SET last_error = ?2 WHERE id = ?1 AND last_error IS NOT ?2",
        params![contact_account_id, error],
    )? > 0)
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
pub fn put_books(conn: &Connection, contact_account_id: i64, books: &[Book]) -> Result<BooksPut> {
    let mut put = BooksPut::default();
    for book in books {
        let stored = conn
            .query_row(
                "SELECT name, sort_order, is_default, is_subscribed, may_write
                 FROM jmap_address_books WHERE contact_account_id = ?1 AND remote_id = ?2",
                params![contact_account_id, book.remote_id],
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
               (contact_account_id, remote_id, name, sort_order, is_default, is_subscribed, may_write)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (contact_account_id, remote_id) DO UPDATE SET name = excluded.name,
               sort_order = excluded.sort_order, is_default = excluded.is_default,
               is_subscribed = excluded.is_subscribed, may_write = excluded.may_write",
            params![
                contact_account_id,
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
    contact_account_id: i64,
    remote_ids: &[String],
    keep: bool,
) -> Result<bool> {
    let listed = remote_ids.iter().collect::<HashSet<_>>();
    let stored = conn
        .prepare("SELECT id, remote_id FROM jmap_address_books WHERE contact_account_id = ?1")?
        .query_map([contact_account_id], |row| {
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

/// Whether the card in the row `card` of `jmap_cards` takes changes, in SQL:
/// every address book the server's card names is here, and takes them. One
/// that is also in an address book the user can't see, as when its owner
/// stopped sharing that, is refused with them.
pub(super) fn takes_changes(card: &str) -> String {
    format!(
        "(SELECT count(*) FROM jmap_card_books l JOIN jmap_address_books b ON b.id = l.book_id
          WHERE l.card_id = {card}.id AND b.may_write = 1) >= max({card}.books_named, 1)"
    )
}

/// Whether the version of a contact on this device can go up to its card in
/// the row `card` of `jmap_cards`, in SQL: as a change of it, or as a new one
/// once the server deleted it, which an address book here has to take.
pub(super) fn takes_this_version(card: &str) -> String {
    format!(
        "CASE {card}.conflict_deleted WHEN 1 THEN EXISTS (
           SELECT 1 FROM jmap_address_books b
           WHERE b.contact_account_id = {card}.contact_account_id AND b.is_subscribed = 1
             AND b.may_write = 1)
         ELSE {} END",
        takes_changes(card)
    )
}

/// Links each card to the address books its JSON names that this device
/// has since come to know, as a card can name one that is new on the
/// server before the address book changes show it.
pub fn relink_cards(conn: &Connection, contact_account_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO jmap_card_books (card_id, book_id)
         SELECT c.id, b.id FROM jmap_cards c, json_each(c.card, '$.addressBookIds') j
         JOIN jmap_address_books b ON b.contact_account_id = c.contact_account_id AND b.remote_id = j.key
         WHERE c.contact_account_id = ?1 AND j.type = 'true'
         UNION ALL
         SELECT c.id, b.id FROM jmap_cards c
         JOIN jmap_address_books b ON b.contact_account_id = c.contact_account_id
           AND b.remote_id = c.card ->> '$.addressBookId'
         WHERE c.contact_account_id = ?1",
        [contact_account_id],
    )?;
    Ok(())
}

/// The address books of a [`ContactAccount`] as this device keeps them.
pub fn books(conn: &Connection, contact_account_id: i64) -> Result<Vec<Book>> {
    let mut statement = conn.prepare(
        "SELECT remote_id, name, sort_order, is_default, is_subscribed, may_write
         FROM jmap_address_books WHERE contact_account_id = ?1 ORDER BY id",
    )?;
    let books = statement
        .query_map([contact_account_id], |row| {
            Ok(Book {
                remote_id: row.get(0)?,
                name: row.get(1)?,
                sort_order: row.get(2)?,
                is_default: row.get(3)?,
                is_subscribed: row.get(4)?,
                may_write: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(books)
}

/// The accounts on the account's server whose contacts sync here beside its
/// own, as others share them, so that pushes of their changes are worth
/// hearing.
pub fn synced_others(conn: &Connection, account_id: i64) -> Result<Vec<String>> {
    Ok(others(conn, account_id)?
        .into_iter()
        .filter(|theirs| theirs.enabled)
        .map(|theirs| theirs.remote_account_id)
        .collect())
}

/// Which cards of a [`ContactAccount`] show here: those in an address book
/// that the user subscribed to. One that this device doesn't know is new, as
/// the user's own new ones are subscribed to. In an account that is someone
/// else's, `shared`, it may also be one the user can't see, so there it
/// counts only for cards that are in no other.
pub struct ShownBooks {
    known: HashSet<String>,
    subscribed: HashSet<String>,
    shared: bool,
}

impl ShownBooks {
    pub fn of(conn: &Connection, contact_account_id: i64, shared: bool) -> Result<Self> {
        let known = conn
            .prepare("SELECT remote_id FROM jmap_address_books WHERE contact_account_id = ?1")?
            .query_map([contact_account_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            known,
            subscribed: subscribed_books(conn, contact_account_id)?,
            shared,
        })
    }

    /// Whether a card in `books` shows.
    pub fn show(&self, books: &[String]) -> bool {
        let unknown = |book: &String| !self.known.contains(book);
        let new = if self.shared {
            !books.is_empty() && books.iter().all(unknown)
        } else {
            books.iter().any(unknown)
        };
        new || books.iter().any(|book| self.subscribed.contains(book))
    }
}

/// The address books of the account the user subscribed to, by remote id.
pub fn subscribed_books(conn: &Connection, contact_account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare(
            "SELECT remote_id FROM jmap_address_books
             WHERE contact_account_id = ?1 AND is_subscribed = 1",
        )?
        .query_map([contact_account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Removes the cards no address book the user subscribed to holds any
/// more, with their entries, except those whose changes wait to upload.
/// Returns whether there were any.
pub fn remove_unsubscribed(conn: &Connection, contact_account_id: i64) -> Result<bool> {
    let cards = conn
        .prepare(
            "SELECT id, entry_id FROM jmap_cards c WHERE contact_account_id = ?1 AND dirty = 0
               AND NOT EXISTS (
                 SELECT 1 FROM jmap_card_books l JOIN jmap_address_books b ON b.id = l.book_id
                 WHERE l.card_id = c.id AND b.is_subscribed = 1)",
        )?
        .query_map([contact_account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (card, entry) in &cards {
        forget_card(conn, *card, *entry)?;
    }
    Ok(!cards.is_empty())
}

/// Settles the changes that wait for cards which take none any more, as
/// whoever shares them withdrew that. What the user edited of a card that is
/// in no address book here now stays on this device alone, as it does once
/// nothing is shared any more (see [`forget`]), and so does a new contact
/// that no address book here takes. Any other edit waits beside the server's
/// version for the user to choose, and a contact they deleted shows again. In
/// an account that isn't someone else's, `shared`, an address book that isn't
/// here is new on the server, or yet to be made, and its cards wait for it.
/// Returns whether any contact changed.
pub fn settle_refused(conn: &Connection, contact_account_id: i64, shared: bool) -> Result<bool> {
    struct Waiting {
        card_id: i64,
        entry: i64,
        document: String,
        card: Option<String>,
        deleted: bool,
        in_conflict: bool,
        books_here: i64,
        books_named: i64,
    }
    // The + keeps SQLite from reading every card by its remote id.
    let waiting = conn
        .prepare(&format!(
            "SELECT c.id, c.entry_id, e.document, c.card, c.deleted,
                    c.conflict_card IS NOT NULL OR c.conflict_deleted = 1,
                    (SELECT count(*) FROM jmap_card_books l WHERE l.card_id = c.id), c.books_named
             FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.contact_account_id = ?1 AND c.dirty = 1 AND +c.remote_id IS NOT NULL
               AND NOT {}",
            takes_changes("c")
        ))?
        .query_map([contact_account_id], |row| {
            Ok(Waiting {
                card_id: row.get(0)?,
                entry: row.get(1)?,
                document: row.get(2)?,
                card: row.get(3)?,
                deleted: row.get(4)?,
                in_conflict: row.get(5)?,
                books_here: row.get(6)?,
                books_named: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut settled = false;
    for waiting in waiting {
        let Waiting { card_id, entry, .. } = waiting;
        if !shared && waiting.books_here < waiting.books_named.max(1) {
            continue;
        }
        if waiting.books_here == 0 {
            if waiting.deleted {
                forget_card(conn, card_id, Some(entry))?;
            } else {
                keep_here(conn, contact_account_id, card_id, entry)?;
            }
            settled = true;
            continue;
        }
        if waiting.in_conflict {
            continue;
        }
        let server = waiting
            .card
            .and_then(|card| serde_json::from_str(&card).ok())
            .and_then(|card| changes::shown(&card, &waiting.document).ok());
        let Some(server) = server else {
            continue;
        };
        if waiting.deleted {
            contact_entries::store(conn, Some(entry), &Card::parse(server)?)?;
            conn.execute(
                "UPDATE jmap_cards SET dirty = 0, deleted = 0, refused = NULL WHERE id = ?1",
                [card_id],
            )?;
        } else {
            conn.execute(
                "UPDATE jmap_cards SET conflict_card = card, conflict_document = ?2, refused = NULL
                 WHERE id = ?1",
                params![card_id, server],
            )?;
            bump_entry_revision(conn, Some(entry))?;
        }
        settled = true;
    }
    if !shared {
        return Ok(settled);
    }
    let new = conn
        .prepare(
            "SELECT id, entry_id FROM jmap_cards
             WHERE contact_account_id = ?1 AND dirty = 1 AND +remote_id IS NULL
               AND entry_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM jmap_address_books
                 WHERE contact_account_id = ?1 AND is_subscribed = 1 AND may_write = 1)",
        )?
        .query_map([contact_account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
    for (card_id, entry) in &new {
        keep_here(conn, contact_account_id, *card_id, *entry)?;
    }
    Ok(settled || !new.is_empty())
}

/// Keeps `entry`, whose change never reached the server, on this device
/// alone, and no longer as its card `card_id`.
fn keep_here(conn: &Connection, contact_account_id: i64, card_id: i64, entry: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE contact_entries SET detached_unsynced = 1, detached_revision = revision,
               detached_from = {KEPT_FROM}
             WHERE id = ?2"
        ),
        [contact_account_id, entry],
    )?;
    conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [card_id])?;
    Ok(())
}

/// The account's cards on this device that the server has, by remote id.
pub fn card_ids(conn: &Connection, contact_account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare(
            "SELECT remote_id FROM jmap_cards WHERE contact_account_id = ?1 AND remote_id IS NOT NULL",
        )?
        .query_map([contact_account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether a change of the card waits to upload.
pub fn has_change(conn: &Connection, contact_account_id: i64, remote_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT dirty FROM jmap_cards WHERE contact_account_id = ?1 AND remote_id = ?2",
            params![contact_account_id, remote_id],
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
    contact_account_id: i64,
    remote_id: &str,
) -> Result<Vec<(String, String)>> {
    let versions = conn
        .query_row(
            "SELECT c.card, e.document, c.conflict_card, c.conflict_document
             FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.contact_account_id = ?1 AND c.remote_id = ?2",
            params![contact_account_id, remote_id],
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
    fn find(conn: &Connection, contact_account_id: i64, remote_id: &str) -> Result<Option<Self>> {
        Ok(conn
            .query_row(
                "SELECT c.id, c.entry_id, e.document, c.card, c.dirty, c.deleted,
                        c.conflict_card, c.conflict_deleted
                 FROM jmap_cards c LEFT JOIN contact_entries e ON e.id = c.entry_id
                 WHERE c.contact_account_id = ?1 AND c.remote_id = ?2",
                params![contact_account_id, remote_id],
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
/// into a contact kept on this device from this account or its owner (see
/// [`kept`]), or else into a new entry. Returns whether an entry changed.
pub fn put_card(
    conn: &Connection,
    contact_account_id: i64,
    remote_id: &str,
    card: &str,
    books: &[String],
    converted: std::result::Result<&Card, &str>,
) -> Result<bool> {
    let (card_id, changed) = match Stored::find(conn, contact_account_id, remote_id)? {
        Some(stored) if stored.entry.is_some() && stored.dirty => {
            (stored.id, put_over_change(conn, &stored, card, converted)?)
        }
        Some(stored) if stored.entry.is_some() => {
            (stored.id, put_over(conn, &stored, card, converted)?)
        }
        stored => put_new(
            conn,
            contact_account_id,
            remote_id,
            stored.map(|stored| stored.id),
            card,
            converted,
        )?,
    };
    conn.execute(
        "UPDATE jmap_cards SET books_named = ?2 WHERE id = ?1",
        params![card_id, books.len() as i64],
    )?;
    conn.execute("DELETE FROM jmap_card_books WHERE card_id = ?1", [card_id])?;
    for book in books {
        conn.execute(
            "INSERT OR IGNORE INTO jmap_card_books (card_id, book_id)
             SELECT ?1, id FROM jmap_address_books WHERE contact_account_id = ?2 AND remote_id = ?3",
            params![card_id, contact_account_id, book],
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
    contact_account_id: i64,
    remote_id: &str,
    row: Option<i64>,
    card: &str,
    converted: std::result::Result<&Card, &str>,
) -> Result<(i64, bool)> {
    let insert = |entry: Option<i64>, error: Option<&str>| -> Result<i64> {
        Ok(conn.query_row(
            "INSERT INTO jmap_cards (contact_account_id, remote_id, entry_id, card, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (contact_account_id, remote_id) DO UPDATE SET entry_id = excluded.entry_id,
               card = excluded.card, last_error = excluded.last_error
             RETURNING id",
            params![contact_account_id, remote_id, entry, card, error],
            |row| row.get(0),
        )?)
    };
    let converted = match converted {
        Ok(converted) => converted,
        Err(error) => return Ok((insert(None, Some(error))?, false)),
    };
    if let Some(uid) = vcard::uid(converted.document()) {
        if let Some((made, entry)) = made_here(conn, contact_account_id, &uid)? {
            if let Some(row) = row {
                conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [row])?;
            }
            return Ok((made, link(conn, made, entry, remote_id, card, converted)?));
        }
        if let Some(entry) = kept(conn, contact_account_id, &uid)? {
            let id = insert(Some(entry), None)?;
            return Ok((id, link(conn, id, entry, remote_id, card, converted)?));
        }
    }
    let entry = contact_entries::store(conn, None, converted)?;
    Ok((insert(Some(entry), None)?, true))
}

/// A contact made on this device for the account, with this UID, that
/// waits for the server to create its card.
fn made_here(conn: &Connection, contact_account_id: i64, uid: &str) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .query_row(
            "SELECT c.id, c.entry_id FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.contact_account_id = ?1 AND c.remote_id IS NULL AND e.uid = ?2
             ORDER BY c.id LIMIT 1",
            params![contact_account_id, uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// A contact kept on this device from the account (see
/// [`note_kept_contacts`]) with this UID that shows no other card. For
/// someone else's, rather one kept from them: by what the server calls their
/// account (see [`forget_contacts`]), by their address, as those of a mailbox
/// were kept before that was recorded, or by the address of the CardDAV
/// address book it was in, which names them (see [`carry`]).
fn kept(conn: &Connection, contact_account_id: i64, uid: &str) -> Result<Option<i64>> {
    let (account, owner, address): (String, Option<String>, Option<String>) = conn.query_row(
        "SELECT a.email, c.remote_name, c.owner_address
         FROM jmap_contact_accounts c JOIN accounts a ON a.id = c.account_id WHERE c.id = ?1",
        [contact_account_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let owner = owner.as_slice();
    let theirs = |from: &str| {
        let mut names = owner.iter().chain(&address);
        names.any(|name| name.eq_ignore_ascii_case(from)) || belongs_to(from, owner)
    };
    let mut statement = conn.prepare_cached(
        "SELECT id, detached_from FROM contact_entries e
         WHERE uid = ?1 AND detached_from IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
           AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
         ORDER BY id",
    )?;
    let mut from_the_account = None;
    let mut rows = statement.query([uid])?;
    while let Some(row) = rows.next()? {
        let (entry, from): (i64, String) = (row.get(0)?, row.get(1)?);
        if theirs(&from) {
            return Ok(Some(entry));
        }
        if from.eq_ignore_ascii_case(&account) {
            from_the_account.get_or_insert(entry);
        }
    }
    Ok(from_the_account)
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
pub fn remove_card(conn: &Connection, contact_account_id: i64, remote_id: &str) -> Result<bool> {
    let Some(stored) = Stored::find(conn, contact_account_id, remote_id)? else {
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

/// The changes of a [`ContactAccount`]'s contacts ready to upload, the earliest
/// first, but none in `skipped`: at most `limit`, and as many more than
/// one as `budget` bytes of cards hold. Conflicts, and cards whose last
/// version couldn't be read, wait for the user or the server. A refused
/// change goes again, as the server may take it now.
pub fn pending_uploads(
    conn: &Connection,
    contact_account_id: i64,
    skipped: &[i64],
    limit: usize,
    budget: usize,
) -> Result<Vec<Upload>> {
    let ready = format!(
        "FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
         JOIN jmap_contact_accounts a ON a.id = c.contact_account_id
         WHERE c.contact_account_id = ?1 AND a.available = 1 AND c.dirty = 1
           AND c.last_error IS NULL AND c.conflict_card IS NULL AND c.conflict_deleted = 0
           AND (c.remote_id IS NULL OR {})
           AND c.id NOT IN (SELECT value FROM json_each(?2))",
        takes_changes("c")
    );
    let skipped = serde_json::to_string(skipped)?;
    let sizes = conn
        .prepare(&format!(
            "SELECT c.id, length(e.document) + COALESCE(length(c.card), 0) {ready}
             ORDER BY c.id LIMIT ?3"
        ))?
        .query_map(params![contact_account_id, skipped, limit as i64], |row| {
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
pub fn creation_book(
    conn: &Connection,
    contact_account_id: i64,
    card_id: i64,
) -> Result<Option<String>> {
    let Some((book, remote_id)) = conn
        .query_row(
            "SELECT b.id, b.remote_id FROM jmap_address_books b
             LEFT JOIN jmap_card_books l ON l.book_id = b.id AND l.card_id = ?2
             WHERE b.contact_account_id = ?1 AND b.is_subscribed = 1 AND b.may_write = 1
             ORDER BY l.card_id IS NULL, b.is_default DESC, b.sort_order, b.id LIMIT 1",
            params![contact_account_id, card_id],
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
pub fn names_one_book(conn: &Connection, contact_account_id: i64) -> Result<Option<bool>> {
    // A server names them one way only.
    Ok(conn
        .query_row(
            "SELECT card ->> '$.addressBookId' IS NOT NULL FROM jmap_cards
             WHERE contact_account_id = ?1 AND card IS NOT NULL LIMIT 1",
            [contact_account_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether the card is of a contact made on this device that the server
/// has no card of yet.
pub fn is_new(conn: &Connection, contact_account_id: i64, card_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards
           WHERE id = ?1 AND contact_account_id = ?2 AND remote_id IS NULL)",
        params![card_id, contact_account_id],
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

/// The address book of a [`ContactAccount`] that a contact made for it on
/// this device goes to, with its name: the default among those the user
/// subscribed to and may add to.
pub fn new_contact_book(
    conn: &Connection,
    contact_account_id: i64,
) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT b.id, b.name FROM jmap_address_books b
             JOIN jmap_contact_accounts a ON a.id = b.contact_account_id
             WHERE b.contact_account_id = ?1 AND a.available = 1 AND b.is_subscribed = 1
               AND b.may_write = 1
             ORDER BY b.is_default DESC, b.sort_order, b.id LIMIT 1",
            [contact_account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Queues a contact made on this device for upload to the account's own
/// address books, to the one [`new_contact_book`] says. Returns false when
/// none takes it. New contacts never go to someone else's by themselves.
pub fn attach_new_contact(conn: &Connection, account_id: i64, entry_id: i64) -> Result<bool> {
    match of_account(conn, account_id)? {
        Some(own) => attach_new_contact_to(conn, own.id, entry_id),
        None => Ok(false),
    }
}

/// Queues a contact made on this device for upload to the address books of a
/// [`ContactAccount`], as [`attach_new_contact`] does to the account's own.
pub fn attach_new_contact_to(
    conn: &Connection,
    contact_account_id: i64,
    entry_id: i64,
) -> Result<bool> {
    if conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_cards WHERE entry_id = ?1)",
        [entry_id],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    let Some((book, _)) = new_contact_book(conn, contact_account_id)? else {
        return Ok(false);
    };
    let card: i64 = conn.query_row(
        "INSERT INTO jmap_cards (contact_account_id, entry_id, dirty, revision) VALUES (?1, ?2, 1, 1)
         RETURNING id",
        params![contact_account_id, entry_id],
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
/// as a new card when the server deleted it, which an address book has to
/// take. Returns false when no JMAP card shows the entry.
pub fn resolve_conflict(
    conn: &Connection,
    entry: i64,
    revision: i64,
    keep_local: bool,
) -> Result<bool> {
    let Some((card_id, actual, server, document, server_deleted, writable)) = conn
        .query_row(
            &format!(
                "SELECT c.id, e.revision, c.conflict_card, c.conflict_document, c.conflict_deleted,
                        a.available = 1 AND {}
                 FROM jmap_cards c JOIN contact_entries e ON e.id = c.entry_id
                 JOIN jmap_contact_accounts a ON a.id = c.contact_account_id
                 WHERE c.entry_id = ?1",
                takes_this_version("c")
            ),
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
    if let Some(own) = of_account(conn, account_id)? {
        clear(conn, own.id)?;
        keep_carried(conn, account_id, &[])?;
    }
    set_available(conn, account_id, false)?;
    Ok(())
}

/// Notes on the contacts of an account's JMAP cards, which stay on this
/// device when the account goes, the account they were kept from and their
/// revisions then, as `repo::carddav::note_kept_contacts` does for CardDAV
/// cards. Those whose deletion never reached the server go, and so do those
/// that others share with the account (see [`forget_others`]).
pub(super) fn note_kept_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    forget_others(conn, account_id)?;
    let Some(own) = of_account(conn, account_id)? else {
        return Ok(());
    };
    keep_unsynced(conn, own.id)?;
    conn.execute(
        "UPDATE contact_entries SET detached_from = (SELECT email FROM accounts WHERE id = ?1),
           detached_revision = revision
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE contact_account_id = ?2)",
        params![account_id, own.id],
    )?;
    Ok(())
}

/// An address book that someone else shares with an account, as it showed
/// here over CardDAV before a switch to the account's JMAP server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Carried {
    /// Its CardDAV address, which names whose it is.
    pub url: String,
    pub name: String,
}

/// Keeps `books`, which showed over CardDAV until now and are the account's
/// JMAP server's, for that to show those that are still shared (see
/// [`crate::jmap::contacts`]). Their contacts stay meanwhile, each kept from
/// the address of its address book. Returns whether the server offers
/// contacts, and so takes them.
pub(super) fn carry(conn: &Connection, account_id: i64, books: &[Carried]) -> Result<bool> {
    let offered = is_offered(conn, account_id)?;
    if offered {
        keep_carried(conn, account_id, books)?;
    }
    Ok(offered)
}

/// What a switch from CardDAV left of the address books that others share
/// with the account, until the server said which they are.
pub fn others_carried(conn: &Connection, account_id: i64) -> Result<Vec<Carried>> {
    let carried: Option<String> = conn
        .query_row(
            "SELECT carried FROM jmap_contact_accounts
             WHERE account_id = ?1 AND owner_name IS NULL",
            [account_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(carried
        .and_then(|carried| serde_json::from_str(&carried).ok())
        .unwrap_or_default())
}

/// Keeps `waiting` alone of [`others_carried`].
pub fn keep_carried(conn: &Connection, account_id: i64, waiting: &[Carried]) -> Result<()> {
    let waiting = (!waiting.is_empty())
        .then(|| serde_json::to_string(waiting))
        .transpose()?;
    conn.execute(
        "UPDATE jmap_contact_accounts SET carried = ?2
         WHERE account_id = ?1 AND owner_name IS NULL",
        params![account_id, waiting],
    )?;
    Ok(())
}

/// Leaves the account's contacts to CardDAV, which lists those that others
/// share among the user's own. Returns whether it had any.
pub fn give_way(conn: &Connection, account_id: i64) -> Result<bool> {
    keep_carried(conn, account_id, &[])?;
    leave(conn, account_id)
}

/// Whether the contact `e` is as it was when a switch from CardDAV kept it, in
/// SQL: no change made here waits in it, and it shows no card.
const AS_KEPT: &str = "(e.detached_unsynced = 0 AND e.detached_revision IS e.revision
  AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
  AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id))";

/// Drops the contacts that a switch from CardDAV kept from the address book
/// at `url`, but for those that changed here and never reached the server,
/// and for all of them while that waits to be turned on again. Returns
/// whether there were any.
pub fn drop_kept_from(conn: &Connection, url: &str) -> Result<bool> {
    Ok(!is_carried(conn, url)?
        && conn.execute(
            &format!("DELETE FROM contact_entries AS e WHERE detached_from = ?1 AND {AS_KEPT}"),
            [url],
        )? > 0)
}

/// Whether the address book at `url` waits to be turned on again after a
/// switch of any account here (see [`others_carried`]).
fn is_carried(conn: &Connection, url: &str) -> Result<bool> {
    let accounts = conn
        .prepare_cached("SELECT account_id FROM jmap_contact_accounts WHERE carried IS NOT NULL")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for account in accounts {
        if others_carried(conn, account)?
            .iter()
            .any(|left| left.url == url)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The CardDAV addresses that a switch kept contacts from, of the address
/// books of whoever the server of `account_id` calls `owner`.
fn kept_addresses(conn: &Connection, account_id: i64, owner: &str) -> Result<Vec<String>> {
    let mut kept = conn
        .prepare_cached(
            "SELECT DISTINCT detached_from FROM contact_entries
             WHERE detached_from GLOB 'http*://*'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let owner = [owner.to_owned()];
    kept.retain(|url| belongs_to(url, &owner));
    if kept.is_empty() {
        return Ok(kept);
    }
    let server = accounts::get_config(conn, account_id)?
        .map(|account| account.jmap_url)
        .unwrap_or_default();
    kept.retain(|url| crate::same_origin(url, &server));
    Ok(kept)
}

/// The address books of whoever the server of `account_id` calls `owner`
/// that a switch from CardDAV kept contacts from which are still as they
/// were, by their addresses there, but for those that wait to be turned on
/// again. A listing of all of the owner's cards takes over the ones it has,
/// and the rest is left over. There are none while another account has yet to
/// list them, as its switch may have kept them.
pub fn left_over(conn: &Connection, account_id: i64, owner: Option<&str>) -> Result<Vec<String>> {
    let mut left = Vec::new();
    let Some(owner) = owner else {
        return Ok(left);
    };
    let kept = kept_addresses(conn, account_id, owner)?;
    if kept.is_empty() || another_lists_first(conn, account_id, owner)? {
        return Ok(left);
    }
    for url in kept {
        let as_kept: bool = conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM contact_entries e
                                WHERE detached_from = ?1 AND {AS_KEPT})"
            ),
            [&url],
            |row| row.get(0),
        )?;
        if as_kept && !is_carried(conn, &url)? {
            left.push(url);
        }
    }
    Ok(left)
}

/// Whether another account here on the server of `account_id` has yet to list
/// all contacts of whoever that calls `owner`.
fn another_lists_first(conn: &Connection, account_id: i64, owner: &str) -> Result<bool> {
    let others = conn
        .prepare_cached(
            "SELECT account_id FROM jmap_contact_accounts
             WHERE remote_name = ?1 AND account_id <> ?2
               AND card_state IS NULL AND available = 1 AND enabled = 1",
        )?
        .query_map(params![owner, account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for other in others {
        if on_one_server(conn, other, account_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Drops what is [`left_over`]. Returns whether there was any.
pub fn drop_left_over(conn: &Connection, account_id: i64, owner: Option<&str>) -> Result<bool> {
    let mut dropped = false;
    for url in left_over(conn, account_id, owner)? {
        dropped |= drop_kept_from(conn, &url)?;
    }
    Ok(dropped)
}

/// Settles what a switch from CardDAV kept of the address book at `url`,
/// which waits no longer to be turned on again: it is, or it stays off. While
/// its owner's contacts sync here, that is for their next sync (see
/// [`left_over`]). Otherwise it goes at once. Returns whether any did.
pub fn settle_carried(conn: &Connection, account_id: i64, url: &str) -> Result<bool> {
    let someone_elses = conn
        .prepare_cached(contact_account_select!(
            "remote_name IS NOT NULL AND available = 1"
        ))?
        .query_map([], contact_account_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for theirs in someone_elses {
        if belongs_to(url, theirs.remote_name.as_slice())
            && on_one_server(conn, theirs.account_id, account_id)?
        {
            return Ok(false);
        }
    }
    drop_kept_from(conn, url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carddav::discovery::DiscoveredAddressBook;
    use crate::db::{
        repo::{accounts, carddav, contacts},
        testutil,
    };
    use crate::models::{ContactSync, ContactsOf, NewContactsFor};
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

    /// The entry that shows a card of the [`ContactAccount`] with the id
    /// `contacts`.
    fn entry(conn: &Connection, contacts: i64, remote_id: &str) -> Option<i64> {
        conn.query_row(
            "SELECT entry_id FROM jmap_cards WHERE contact_account_id = ?1 AND remote_id = ?2",
            params![contacts, remote_id],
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
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(
            &conn,
            own,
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
                own,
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
                own,
                "c1",
                "{}",
                &books(&["work", "personal"]),
                Ok(&ada)
            )
            .unwrap()
        );
        let id = entry(&conn, own, "c1").unwrap();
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
            own,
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
                own,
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
        assert!(remove_card(&conn, own, "c1").unwrap());
        assert!(contacts::get_record(&conn, id).unwrap().is_none());
        assert!(!remove_card(&conn, own, "c1").unwrap());
    }

    /// The changes of the first account's own contacts that wait to upload.
    fn pending(conn: &Connection) -> Vec<Upload> {
        let own = of_account(conn, 1).unwrap().unwrap().id;
        pending_uploads(conn, own, &[], 100, 1 << 20).unwrap()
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
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        let synced = |name: &str| r#"{"id":"c1"}"#.replace("c1", name);
        put_card(
            &conn,
            own,
            "c1",
            &synced("c1"),
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        let id = entry(&conn, own, "c1").unwrap();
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
            own,
            "c2",
            &synced("c2"),
            &books(&["personal"]),
            Ok(&card("bob", "Bob")),
        )
        .unwrap();
        let bob = entry(&conn, own, "c2").unwrap();
        rename(&conn, id, "Ada");
        rename(&conn, bob, "Robert");
        assert_eq!(pending(&conn).len(), 2);
        let first = pending_uploads(&conn, own, &[], 100, 1).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(
            pending_uploads(&conn, own, &[], 1, 1 << 20).unwrap().len(),
            1
        );
        let rest = pending_uploads(&conn, own, &[first[0].id], 100, 1 << 20).unwrap();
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
            card_ids(&conn, own).unwrap(),
            HashSet::from(["c2".to_owned()])
        );
    }

    #[test]
    fn new_contacts_go_to_an_address_book_the_user_may_add_to() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(
            &conn,
            own,
            &[Book {
                is_default: true,
                may_write: false,
                ..book("shared", "Shared", true)
            }],
        )
        .unwrap();
        let ada = contact_entries::store(&conn, None, &card("ada", "Ada")).unwrap();
        let destination = || {
            let new = NewContactsFor {
                account_id: 1,
                shared_by: None,
            };
            let destination = contact_entries::destination(&conn, new).unwrap();
            destination.map(|(_, name)| name)
        };
        assert!(!attach_new_contact(&conn, 1, ada).unwrap());
        assert_eq!(destination(), None);
        put_books(
            &conn,
            own,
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
        assert!(is_new(&conn, own, upload.id).unwrap());
        assert_eq!(
            creation_book(&conn, own, upload.id).unwrap().as_deref(),
            Some("personal")
        );
        // Unsubscribed, it goes to another the user may add to.
        put_books(&conn, own, &[book("personal", "Personal", false)]).unwrap();
        put_books(&conn, own, &[book("hidden", "Hidden", true)]).unwrap();
        assert_eq!(
            creation_book(&conn, own, upload.id).unwrap().as_deref(),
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
        assert_eq!(entry(&conn, own, "c1"), Some(ada));
        assert!(!is_new(&conn, own, upload.id).unwrap());
        assert_eq!(state(&conn, ada), ("Ada".into(), ContactSync::Synced));
        // A card the server has already with a new contact's UID shows in
        // it, as when the answer to its creation got lost.
        let cyd = contact_entries::store(&conn, None, &card("cyd", "Cyd")).unwrap();
        assert!(attach_new_contact(&conn, 1, cyd).unwrap());
        assert!(
            !put_card(
                &conn,
                own,
                "c3",
                "{}",
                &books(&["hidden"]),
                Ok(&card("cyd", "Cyd"))
            )
            .unwrap()
        );
        assert_eq!(entry(&conn, own, "c3"), Some(cyd));
        assert_eq!(state(&conn, cyd), ("Cyd".into(), ContactSync::Synced));
        assert!(pending(&conn).is_empty());
    }

    #[test]
    fn conflicts_wait_for_the_user_to_choose() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        let put = |conn: &Connection, json: &str, name: &str| {
            put_card(
                conn,
                own,
                "c1",
                json,
                &books(&["personal"]),
                Ok(&card("ada", name)),
            )
            .unwrap()
        };
        put(&conn, r#"{"v":1}"#, "Ada");
        let id = entry(&conn, own, "c1").unwrap();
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
        assert!(remove_card(&conn, own, "c1").unwrap());
        assert!(!remove_card(&conn, own, "c1").unwrap());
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
        assert!(remove_card(&conn, own, "c2").unwrap());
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
                let own = open(&conn, 1, "remote").unwrap().id;
                put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
                let put = |phone: &str| {
                    let card = served(phone, "Old");
                    let shown = changes::shown(card.as_object().unwrap(), "").unwrap();
                    put_card(
                        &conn,
                        own,
                        "c1",
                        &card.to_string(),
                        &books(&["personal"]),
                        Ok(&Card::parse(shown).unwrap()),
                    )
                    .unwrap()
                };
                put("123");
                let id = entry(&conn, own, "c1").unwrap();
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
            let own = open(&conn, 1, "remote").unwrap().id;
            put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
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
                    own,
                    "c1",
                    &card.to_string(),
                    &books(&["personal"]),
                    Ok(&Card::parse(shown).unwrap()),
                )
                .unwrap()
            };
            put("123", "Old");
            let id = entry(&conn, own, "c1").unwrap();
            let form = || contact_entries::open(&conn, id).unwrap();
            let mut noted = form().unwrap();
            noted.notes = "New".into();
            contact_entries::save(&conn, &noted).unwrap();
            let opened = form().unwrap();
            // Merged with the note that waits, then in conflict with it.
            put("456", "Old");
            assert_ne!(form().unwrap().details.sync, ContactSync::Conflict);
            if deleted {
                assert!(remove_card(&conn, own, "c1").unwrap());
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
            let own = open(&conn, 1, "remote").unwrap().id;
            let share = |may_write: bool| {
                let team = Book {
                    may_write,
                    ..book("team", "Team", true)
                };
                put_books(&conn, own, &[team]).unwrap();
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
                put_card(&conn, own, "c1", &card, &books(&["team"]), Ok(&shown)).unwrap();
            };
            put("123");
            let id = entry(&conn, own, "c1").unwrap();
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
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        for (remote_id, uid) in [("c1", "ada"), ("c2", "bob"), ("c3", "cyd")] {
            put_card(
                &conn,
                own,
                remote_id,
                "{}",
                &books(&["personal"]),
                Ok(&card(uid, uid)),
            )
            .unwrap();
        }
        let [ada, bob, cyd] = ["c1", "c2", "c3"].map(|id| entry(&conn, own, id).unwrap());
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
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        let (ada, bob) = (card("ada", "Ada"), card("bob", "Bob"));
        put_card(&conn, own, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        put_card(&conn, own, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        put_card(
            &conn,
            own,
            "c3",
            "{}",
            &books(&["personal"]),
            Ok(&card("cyd", "Cyd")),
        )
        .unwrap();
        let (kept_ada, kept_bob, cyd) = (
            entry(&conn, own, "c1").unwrap(),
            entry(&conn, own, "c2").unwrap(),
            entry(&conn, own, "c3").unwrap(),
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
        let again = open(&conn, 3, "remote").unwrap().id;
        put_books(&conn, again, &[book("personal", "Personal", true)]).unwrap();
        let renamed = card("ada", "Ada King");
        put_card(
            &conn,
            again,
            "c1",
            "{}",
            &books(&["personal"]),
            Ok(&renamed),
        )
        .unwrap();
        put_card(&conn, again, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        assert_eq!(entry(&conn, again, "c1"), Some(kept_ada));
        let record = contacts::get_record(&conn, kept_ada).unwrap().unwrap();
        assert_eq!(
            (record.name.as_str(), record.details.sync),
            ("Ada King", ContactSync::Synced)
        );
        // One changed meanwhile waits beside the card for the user to choose.
        assert_eq!(entry(&conn, again, "c2"), Some(kept_bob));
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
            let own = open(&conn, 1, "remote").unwrap().id;
            put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
            let with_note = |name: &str| {
                Card::parse(format!(
                    "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:{name}\r\n\
                     NOTE:Code\\r\\nRing\r\nEND:VCARD\r\n"
                ))
                .unwrap()
            };
            let personal = books(&["personal"]);
            put_card(&conn, own, "c1", "{}", &personal, Ok(&with_note("Ada"))).unwrap();
            let ada = entry(&conn, own, "c1").unwrap();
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
            let again = open(&conn, 3, "remote").unwrap().id;
            put_books(&conn, again, &[book("personal", "Personal", true)]).unwrap();
            put_card(
                &conn,
                again,
                "c1",
                "{}",
                &personal,
                Ok(&with_note("Ada King")),
            )
            .unwrap();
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
        let own = open(&conn, 1, "remote").unwrap().id;
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        let ada = card("ada", "Ada");
        put_card(&conn, own, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        let kept = entry(&conn, own, "c1").unwrap();
        // The new server's cards are other cards, so its sync starts over,
        // and finds out whether that server offers contacts.
        move_server(&conn, "https://new.test.dev");
        assert!(card_ids(&conn, own).unwrap().is_empty());
        assert!(super::books(&conn, own).unwrap().is_empty());
        assert!(offered(&conn).unwrap().is_empty());
        let record = contacts::get_record(&conn, kept).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Local);
        // The same card there links the contact again.
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        put_card(&conn, own, "n1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        assert_eq!(entry(&conn, own, "n1"), Some(kept));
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
        let team = open(&conn, 2, "remote").unwrap().id;
        put_books(&conn, team, &[book("team", "Team", true)]).unwrap();
        for (id, uid) in [("c1", "ada"), ("c2", "bob")] {
            put_card(
                &conn,
                team,
                id,
                "{}",
                &books(&["team"]),
                Ok(&card(uid, uid)),
            )
            .unwrap();
        }
        let (ada, bob) = (
            entry(&conn, team, "c1").unwrap(),
            entry(&conn, team, "c2").unwrap(),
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
        let own = open(&conn, 1, "remote").unwrap().id;
        let changed = |arrived: &[&str]| BooksPut {
            changed: true,
            arrived: arrived.iter().map(|id| (*id).to_owned()).collect(),
        };
        assert_eq!(
            put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap(),
            changed(&["personal"])
        );
        // The same address book again changes nothing.
        assert_eq!(
            put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap(),
            BooksPut::default()
        );
        // The card names an address book the next changes bring.
        let json = r#"{"addressBookIds":{"personal":true,"later":true}}"#;
        put_card(
            &conn,
            own,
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
            put_books(&conn, own, &[book("later", "Later", false)]).unwrap(),
            changed(&[])
        );
        relink_cards(&conn, own).unwrap();
        assert_eq!(links(&conn), 2);
        assert!(!remove_unsubscribed(&conn, own).unwrap());
        assert_eq!(
            put_books(&conn, own, &[book("personal", "Personal", false)]).unwrap(),
            changed(&[])
        );
        assert!(remove_unsubscribed(&conn, own).unwrap());
        assert_eq!(entry(&conn, own, "c1"), None);
        assert!(card_ids(&conn, own).unwrap().is_empty());
        // One the user subscribes to again comes back.
        assert_eq!(
            put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap(),
            changed(&["personal"])
        );
        assert_eq!(
            subscribed_books(&conn, own).unwrap(),
            HashSet::from(["personal".to_owned()])
        );
        assert_eq!(super::books(&conn, own).unwrap().len(), 2);
        assert!(remove_books(&conn, own, &books(&["personal"]), true).unwrap());
        assert!(!remove_books(&conn, own, &books(&["personal"]), true).unwrap());
        let left = super::books(&conn, own).unwrap();
        assert_eq!(left, [book("personal", "Personal", true)]);
    }

    #[test]
    fn another_remote_account_or_carddav_starts_over() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let own = open(&conn, 1, "remote").unwrap().id;
        set_card_state(&conn, own, Some("s1")).unwrap();
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        put_card(
            &conn,
            own,
            "c1",
            "{}",
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        let ada = entry(&conn, own, "c1").unwrap();
        assert_eq!(
            open(&conn, 1, "remote").unwrap().card_state.as_deref(),
            Some("s1")
        );
        let other = open(&conn, 1, "elsewhere").unwrap();
        assert_eq!((other.book_state, other.card_state), (None, None));
        assert!(contacts::get_record(&conn, ada).unwrap().is_none());
        put_books(&conn, own, &[book("personal", "Personal", true)]).unwrap();
        put_card(
            &conn,
            own,
            "c1",
            "{}",
            &books(&["personal"]),
            Ok(&card("ada", "Ada")),
        )
        .unwrap();
        set_card_state(&conn, own, Some("s2")).unwrap();
        assert!(forget(&conn, 1).unwrap());
        assert!(!forget(&conn, 1).unwrap());
        // The account stays, so its settings show that the server offers
        // contacts.
        let kept = of_account(&conn, 1).unwrap().unwrap();
        assert_eq!(
            (kept.remote_account_id.as_str(), kept.card_state),
            ("elsewhere", None)
        );
        assert!(super::books(&conn, own).unwrap().is_empty());
    }

    #[test]
    fn the_switch_stays_as_the_user_set_it() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        assert!(offered(&conn).unwrap().is_empty());
        assert!(!set_enabled(&conn, 1, false).unwrap());
        let own = open(&conn, 1, "remote").unwrap();
        assert!(own.enabled);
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
        // A failure is news once, and so is the end of it.
        let finish = |error: Option<&str>, at: i64| finish(&conn, own.id, error, at).unwrap();
        assert!(!finish(None, 3));
        assert!(finish(Some("server down"), 4) && !finish(Some("server down"), 5));
        assert_eq!(
            offered(&conn).unwrap(),
            [JmapContacts {
                last_error: Some("server down".into()),
                ..off
            }]
        );
        assert!(finish(None, 6) && finish(Some("server down"), 7));
        // Starting over, as when CardDAV takes over, drops the error, and
        // so does turning the switch.
        assert!(!forget(&conn, 1).unwrap());
        assert_eq!(offered(&conn).unwrap(), std::slice::from_ref(&off));
        assert!(finish(Some("server down"), 8));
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

    /// Whoever the server has as `address`, in the account `remote`.
    fn sharer(remote: &str, name: &str, address: &str) -> SharersAccount {
        SharersAccount {
            sharer: Sharer {
                remote_account_id: remote.into(),
                owner: ShareOwner {
                    name: name.into(),
                    address: Some(address.into()),
                },
            },
            remote_name: Some(address.into()),
        }
    }

    fn mira() -> SharersAccount {
        sharer("m", "Mira Novak", "mira@test.dev")
    }

    /// Account 1 with an address book of its own, Personal, and one of
    /// Mira's, Suppliers, which has the same id. Returns the ids of the
    /// [`ContactAccount`]s they are in.
    fn with_miras(conn: &Connection) -> (i64, i64) {
        testutil::seed_account(conn);
        let own = open(conn, 1, "remote").unwrap().id;
        assert!(keep_others(conn, 1, &[mira()]).unwrap());
        let theirs = other(conn, 1, "m").unwrap().unwrap().id;
        put_books(conn, own, &[book("b", "Personal", true)]).unwrap();
        put_books(conn, theirs, &[book("b", "Suppliers", true)]).unwrap();
        (own, theirs)
    }

    /// Shows a card named `name` there, whose id is its UID, and returns its
    /// entry.
    fn put(conn: &Connection, contacts: i64, uid: &str, name: &str) -> i64 {
        let json = format!(r#"{{"uid":"{uid}","addressBookIds":{{"b":true}}}}"#);
        let books = books(&["b"]);
        put_card(conn, contacts, uid, &json, &books, Ok(&card(uid, name))).unwrap();
        entry(conn, contacts, uid).unwrap()
    }

    fn found(conn: &Connection, id: i64) -> Option<crate::models::ContactRecord> {
        contacts::get_record(conn, id).unwrap()
    }

    fn page(conn: &Connection, of: Option<ContactsOf>) -> crate::models::ContactRecordPage {
        contacts::list_record_page(conn, "", of, false, false, None, 25).unwrap()
    }

    fn page_names(conn: &Connection, of: Option<ContactsOf>) -> Vec<String> {
        let records = page(conn, of).records.into_iter();
        records.map(|record| record.name).collect()
    }

    #[test]
    fn contacts_that_someone_shares_are_apart_from_the_accounts_own() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        assert!(!keep_others(&conn, 1, &[mira()]).unwrap());
        assert_eq!(others(&conn, 1).unwrap().len(), 1);
        assert_eq!(
            get(&conn, theirs).unwrap().unwrap().sharer(),
            Some(mira().sharer)
        );
        assert_eq!(of_account(&conn, 1).unwrap().unwrap().sharer(), None);
        // One contact is in both, as when Mira passed it on.
        let ada = put(&conn, own, "ada", "Ada");
        let miras = put(&conn, theirs, "ada", "Ada Byron");
        let bob = put(&conn, theirs, "bob", "Bob");
        assert_ne!(ada, miras);
        contact_entries::store(&conn, None, &card("cyd", "Cyd")).unwrap();
        let details = |id: i64| found(&conn, id).unwrap().details;
        assert_eq!(
            details(bob).source.as_deref(),
            Some("Suppliers · Mira Novak")
        );
        assert_eq!(details(bob).shared_by, Some(theirs));
        assert_eq!(details(ada).shared_by, None);

        assert_eq!(page_names(&conn, None), ["Ada", "Ada Byron", "Bob", "Cyd"]);
        let of_mine = Some(ContactsOf::Account(1));
        assert_eq!(page_names(&conn, of_mine), ["Ada", "Cyd"]);
        let of_mira = Some(ContactsOf::Sharer(theirs));
        assert_eq!(page_names(&conn, of_mira), ["Ada Byron", "Bob"]);
        let all = page(&conn, None);
        assert_eq!(all.account_counts, [(1, 2)]);
        let sharers = |owner: ShareOwner, count: usize| {
            [ContactSharer {
                id: theirs,
                account_id: 1,
                owner,
                count,
            }]
        };
        assert_eq!(all.sharers, sharers(mira().sharer.owner, 2));

        // One deleted here is gone, though the server has yet to hear of it,
        // and a new name of hers shows everywhere.
        contact_entries::delete(&conn, bob, details(bob).revision).unwrap();
        let renamed = sharer("m", "Mira Kral", "mira@test.dev");
        assert!(keep_others(&conn, 1, std::slice::from_ref(&renamed)).unwrap());
        let owner = renamed.sharer.owner;
        assert_eq!(page(&conn, None).sharers, sharers(owner, 1));
        assert_eq!(
            details(miras).source.as_deref(),
            Some("Suppliers · Mira Kral")
        );
    }

    #[test]
    fn what_someone_stops_sharing_goes_but_for_changes_made_here() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        let ada = put(&conn, theirs, "ada", "Ada");
        let bob = put(&conn, theirs, "bob", "Bob");
        rename(&conn, bob, "Robert");
        assert!(keep_others(&conn, 1, &[]).unwrap());
        assert!(others(&conn, 1).unwrap().is_empty());
        assert_eq!(found(&conn, ada), None);
        assert_eq!(state(&conn, bob), ("Robert".into(), ContactSync::Detached));
        // It was hers, so no card of the user's own takes it over.
        assert_ne!(put(&conn, own, "bob", "Bob"), bob);
        // Shared again, hers does, and waits for the user to choose.
        assert!(keep_others(&conn, 1, &[mira()]).unwrap());
        let again = other(&conn, 1, "m").unwrap().unwrap().id;
        assert_ne!(again, theirs);
        put_books(&conn, again, &[book("b", "Suppliers", true)]).unwrap();
        assert_eq!(put(&conn, again, "bob", "Bob"), bob);
        assert_eq!(state(&conn, bob), ("Robert".into(), ContactSync::Conflict));
        // They go with the account too, which keeps its own on this device.
        let cyd = put(&conn, again, "cyd", "Cyd");
        let mine = put(&conn, own, "dee", "Dee");
        accounts::delete(&conn, 1).unwrap();
        assert_eq!(found(&conn, cyd), None);
        assert_eq!(state(&conn, mine), ("Dee".into(), ContactSync::Local));
    }

    #[test]
    fn someone_elses_contacts_sync_only_beside_the_accounts_own() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        assert!(!keep_others(&conn, 1, &[mira()]).unwrap());
        assert!(!keep_other(&conn, 1, &mira(), true).unwrap());
        open(&conn, 1, "remote").unwrap();
        // The user's own come with the account, whoever the server lists.
        let mine = sharer("remote", "Me", "me@test.dev");
        assert!(!keep_others(&conn, 1, &[mine]).unwrap());
        // Turned on here, and off, each counts as a change made here.
        set_enabled(&conn, 1, false).unwrap();
        assert!(keep_other(&conn, 1, &mira(), true).unwrap());
        assert!(!keep_other(&conn, 1, &mira(), true).unwrap());
        assert_eq!(others_changed(&conn, 1).unwrap(), 2);
        // They sync while the account's own do.
        let theirs = || other(&conn, 1, "m").unwrap();
        assert!(!theirs().unwrap().enabled);
        assert!(synced_others(&conn, 1).unwrap().is_empty());
        set_enabled(&conn, 1, true).unwrap();
        assert_eq!(synced_others(&conn, 1).unwrap(), ["m"]);
        // Why hers failed shows with the account's, whose own reason comes
        // first.
        let error = || offered(&conn).unwrap().remove(0).last_error;
        finish(&conn, theirs().unwrap().id, Some("hers"), 5).unwrap();
        assert_eq!(error().as_deref(), Some("hers"));
        let own = of_account(&conn, 1).unwrap().unwrap().id;
        finish(&conn, own, Some("mine"), 5).unwrap();
        assert_eq!(error().as_deref(), Some("mine"));
        assert!(keep_other(&conn, 1, &mira(), false).unwrap());
        assert_eq!((theirs(), others_changed(&conn, 1).unwrap()), (None, 3));
        // Without the account's own, there are none beside them.
        keep_others(&conn, 1, &[mira()]).unwrap();
        assert!(set_available(&conn, 1, false).unwrap());
        assert_eq!(theirs(), None);
    }

    /// Whoever's mailbox opens here brings their contacts from then on, with
    /// what this device alone has of them.
    #[test]
    fn a_mailbox_that_opens_takes_over_what_its_owner_shared() {
        let conn = testutil::conn();
        let (_, theirs) = with_miras(&conn);
        add_account(&conn, 2, "mira@test.dev");
        add_account(&conn, 3, "other@test.dev");
        add_account(&conn, 4, "elsewhere@test.dev");
        conn.execute_batch(
            "UPDATE accounts SET jmap_url = 'https://mail.test.dev/';
             UPDATE accounts SET jmap_url = 'https://mail.elsewhere.dev/' WHERE id = 4;",
        )
        .unwrap();
        for (account, remote) in [(3, "o"), (4, "e")] {
            open(&conn, account, remote).unwrap();
            assert!(keep_others(&conn, account, &[mira()]).unwrap());
        }
        let bob = put(&conn, theirs, "bob", "Bob");
        rename(&conn, bob, "Robert");
        let mut favorite = found(&conn, bob).unwrap();
        favorite.is_favorite = true;
        contact_entries::save(&conn, &favorite).unwrap();
        set_card_state(&conn, theirs, Some("s1")).unwrap();
        assert_eq!(present(&conn, 1).unwrap(), HashSet::from(["o".to_owned()]));

        let opened = open(&conn, 2, "m").unwrap();
        assert_eq!((opened.id, opened.account_id), (theirs, 2));
        // The mailbox may see others there, so they are listed again.
        assert_eq!((opened.owner, opened.card_state), (None, None));
        let robert = found(&conn, bob).unwrap();
        assert!(robert.is_favorite);
        assert_eq!(robert.details.sync, ContactSync::Pending);
        assert_eq!(robert.details.shared_by, None);
        assert_eq!(
            robert.details.source.as_deref(),
            Some("Suppliers · mira@test.dev")
        );
        // No one else on that server has them a second time.
        assert!(others(&conn, 1).unwrap().is_empty());
        assert!(others(&conn, 3).unwrap().is_empty());
        assert_eq!(others(&conn, 4).unwrap().len(), 1);
        let here = ["m", "o"].map(str::to_owned);
        assert_eq!(present(&conn, 1).unwrap(), HashSet::from(here));
        assert!(present(&conn, 4).unwrap().is_empty());
    }

    /// The server refuses a change of a card that is also in an address book
    /// the user may only read, or can't see.
    #[test]
    fn a_card_takes_changes_while_all_its_address_books_do() {
        let conn = testutil::conn();
        let (_, theirs) = with_miras(&conn);
        let read = Book {
            may_write: false,
            ..book("r", "Read", true)
        };
        put_books(&conn, theirs, &[book("w", "Written", true), read.clone()]).unwrap();
        let id = put(&conn, theirs, "ada", "Ada");
        let read_only = |named: &[&str]| {
            let json = json!({ "addressBookIds": named
                .iter()
                .map(|book| ((*book).to_owned(), json!(true)))
                .collect::<serde_json::Map<_, _>>() });
            let ada = card("ada", "Ada");
            put_card(
                &conn,
                theirs,
                "ada",
                &json.to_string(),
                &books(named),
                Ok(&ada),
            )
            .unwrap();
            found(&conn, id).unwrap().details.read_only
        };
        assert!(!read_only(&["b"]));
        assert!(!read_only(&["b", "w"]));
        assert!(read_only(&["r"]));
        assert!(read_only(&["b", "r"]));
        assert!(read_only(&["b", "unseen"]));
        // Once the address book shows, or takes changes, so does the card.
        put_books(&conn, theirs, &[book("unseen", "Seen now", true)]).unwrap();
        relink_cards(&conn, theirs).unwrap();
        assert!(!found(&conn, id).unwrap().details.read_only);
        // A change made before that waits here.
        rename(&conn, id, "Ada Byron");
        let waiting = || {
            pending_uploads(&conn, theirs, &[], 100, 1 << 20)
                .unwrap()
                .len()
        };
        assert_eq!(waiting(), 1);
        remove_books(&conn, theirs, &books(&["unseen"]), false).unwrap();
        assert_eq!(waiting(), 0);
    }

    /// Once an address book is no longer shared, or only lets the user read,
    /// the changes that wait for its cards can't go up any more.
    #[test]
    fn changes_that_no_address_book_takes_are_settled() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        put_books(&conn, theirs, &[book("w", "Leads", true)]).unwrap();
        let put = |contacts: i64, name: &str, named: &[&str]| {
            let ids = named
                .iter()
                .map(|book| ((*book).to_owned(), json!(true)))
                .collect::<serde_json::Map<_, _>>();
            let card = json!({
                "@type": "Card", "version": "1.0", "id": name, "uid": name,
                "addressBookIds": ids, "name": { "full": name },
            });
            let shown = changes::shown(card.as_object().unwrap(), "").unwrap();
            let (card, shown) = (card.to_string(), Card::parse(shown).unwrap());
            put_card(&conn, contacts, name, &card, &books(named), Ok(&shown)).unwrap();
            entry(&conn, contacts, name).unwrap()
        };
        let edited = |contacts: i64, name: &str, named: &[&str]| {
            let id = put(contacts, name, named);
            rename(&conn, id, &format!("{name}, edited"));
            id
        };
        let deleted = |name: &str, named: &[&str]| {
            let id = put(theirs, name, named);
            let revision = found(&conn, id).unwrap().details.revision;
            contact_entries::delete(&conn, id, revision).unwrap();
            id
        };
        let (ann, ben) = (edited(theirs, "Ann", &["b"]), deleted("Ben", &["b"]));
        let cleo = edited(theirs, "Cleo", &["b", "w"]);
        let dora = deleted("Dora", &["b", "w"]);
        let (eli, fay) = (edited(theirs, "Eli", &["w"]), deleted("Fay", &["w"]));
        let settle = |contacts: i64| settle_refused(&conn, contacts, contacts == theirs).unwrap();
        let waiting = |contacts: i64| {
            pending_uploads(&conn, contacts, &[], 100, 1 << 20)
                .unwrap()
                .len()
        };
        let now = |id: i64| {
            let record = found(&conn, id).unwrap();
            let details = record.details;
            (record.name, details.sync, details.read_only)
        };
        assert!(!settle(theirs), "an address book takes each of them");
        assert_eq!(waiting(theirs), 6);

        remove_books(&conn, theirs, &books(&["b"]), false).unwrap();
        assert!(settle(theirs));
        assert!(!settle(theirs), "once is enough");
        // Nothing of Mira's has these any more, so the edit is the user's
        // alone. It was of a contact of hers, and waits for that to be back.
        assert_eq!(
            now(ann),
            ("Ann, edited".into(), ContactSync::Detached, false)
        );
        assert_eq!(kept_from(&conn, ann).as_deref(), Some("mira@test.dev"));
        assert_eq!(found(&conn, ben), None);
        // These are still in the other one, but in one the user can't see too.
        assert_eq!(
            now(cleo),
            ("Cleo, edited".into(), ContactSync::Conflict, true)
        );
        assert_eq!(now(dora), ("Dora".into(), ContactSync::Synced, true));
        assert_eq!(now(eli).1, ContactSync::Pending);
        assert_eq!(waiting(theirs), 2);

        let leads = |may_write: bool| {
            let leads = Book {
                may_write,
                ..book("w", "Leads", true)
            };
            put_books(&conn, theirs, &[leads]).unwrap();
        };
        leads(false);
        assert!(settle(theirs));
        assert_eq!(
            now(eli),
            ("Eli, edited".into(), ContactSync::Conflict, true)
        );
        assert_eq!(now(fay), ("Fay".into(), ContactSync::Synced, true));
        assert_eq!(waiting(theirs), 0);
        // The user chooses, theirs once an address book takes that.
        let choose = |id: i64, mine: bool| {
            let revision = found(&conn, id).unwrap().details.revision;
            resolve_conflict(&conn, id, revision, mine).is_ok()
        };
        assert!(!choose(cleo, true) && choose(cleo, false));
        assert_eq!(now(cleo), ("Cleo".into(), ContactSync::Synced, true));
        assert!(!choose(eli, true));
        leads(true);
        assert!(choose(eli, true));
        assert_eq!(
            now(eli),
            ("Eli, edited".into(), ContactSync::Pending, false)
        );
        assert_eq!(waiting(theirs), 1);

        // The user's own account has no address book they can't see, so one
        // that isn't here is new, and its cards wait for it.
        let gus = edited(own, "Gus", &["b"]);
        put(own, "Gus", &["new"]);
        assert!(!settle(own));
        assert_eq!(now(gus).1, ContactSync::Pending);
        put_books(&conn, own, &[book("new", "New", true)]).unwrap();
        relink_cards(&conn, own).unwrap();
        assert!(!settle(own));
        assert_eq!(waiting(own), 1);
    }

    /// So is a new contact for someone that hadn't gone up by then. For the
    /// account's own, there may be an address book yet.
    #[test]
    fn a_new_contact_that_no_address_book_takes_stays_here() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        let made = |name: &str, shared_by: Option<i64>| {
            let mut record = card(name, name).record().clone();
            record.account_ids = vec![1];
            record.details.shared_by = shared_by;
            let id = contact_entries::save(&conn, &record).unwrap();
            contact_entries::attach_new(&conn, &record, id).unwrap();
            id
        };
        let (ada, bob) = (made("Ada", None), made("Bob", Some(theirs)));
        let settle = || {
            [(own, false), (theirs, true)]
                .map(|(contacts, shared)| settle_refused(&conn, contacts, shared).unwrap())
        };
        assert_eq!(settle(), [false, false]);
        // Another one of hers is on, which only lets the user read.
        for contacts in [own, theirs] {
            let read = Book {
                may_write: false,
                ..book("r", "Read", true)
            };
            put_books(&conn, contacts, &[read]).unwrap();
            remove_books(&conn, contacts, &books(&["b"]), false).unwrap();
        }
        assert_eq!(settle(), [false, true]);
        assert_eq!(settle(), [false, false]);
        assert_eq!(state(&conn, ada), ("Ada".into(), ContactSync::Pending));
        assert_eq!(state(&conn, bob), ("Bob".into(), ContactSync::Detached));
        assert_eq!(kept_from(&conn, bob).as_deref(), Some("mira@test.dev"));
        let details = found(&conn, bob).unwrap().details;
        assert!(!details.read_only && !details.shared_in);
    }

    /// The user's version of a contact that the server deleted meanwhile goes
    /// up as a new one, which an address book has to take.
    #[test]
    fn a_contact_deleted_meanwhile_needs_an_address_book_that_takes_it() {
        let conn = testutil::conn();
        let (_, theirs) = with_miras(&conn);
        // One that the user left off takes nothing from here.
        put_books(&conn, theirs, &[book("off", "Off", false)]).unwrap();
        let ada = put(&conn, theirs, "ada", "Ada");
        rename(&conn, ada, "Ada Byron");
        assert!(remove_card(&conn, theirs, "ada").unwrap());
        for may_write in [false, true] {
            let suppliers = Book {
                may_write,
                ..book("b", "Suppliers", true)
            };
            put_books(&conn, theirs, &[suppliers]).unwrap();
            let details = found(&conn, ada).unwrap().details;
            assert_eq!(details.sync, ContactSync::Conflict);
            assert_eq!(details.read_only, !may_write);
            let kept = resolve_conflict(&conn, ada, details.revision, true);
            assert_eq!(kept.is_ok(), may_write);
        }
        assert_eq!(
            state(&conn, ada),
            ("Ada Byron".into(), ContactSync::Pending)
        );
    }

    /// An address book that this device doesn't know is a new one of the
    /// user's own. In someone else's account, it may be one they don't share.
    #[test]
    fn a_card_shows_while_an_address_book_of_it_is_on() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        for (id, shared) in [(own, false), (theirs, true)] {
            put_books(&conn, id, &[book("off", "Off", false)]).unwrap();
            let shown = ShownBooks::of(&conn, id, shared).unwrap();
            let show = |named: &[&str]| shown.show(&books(named));
            assert!(show(&["b"]) && show(&["b", "off"]) && show(&["b", "unknown"]));
            assert!(show(&["unknown"]));
            assert!(!show(&["off"]) && !show(&[]));
            assert_eq!(show(&["off", "unknown"]), !shared);
        }
    }

    /// Cyrus calls whoever shares something by their login, and what is kept
    /// from their mailbox goes by that. Before it was recorded, that went by
    /// the mailbox's address.
    #[test]
    fn an_edit_kept_from_a_mailbox_is_of_what_its_owner_shares() {
        for recorded in [Some("user2"), None] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            open(&conn, 1, "remote").unwrap();
            add_account(&conn, 2, "mira@test.dev");
            let mailbox = open(&conn, 2, "user2").unwrap().id;
            if let Some(name) = recorded {
                set_remote_name(&conn, mailbox, name).unwrap();
            }
            put_books(&conn, mailbox, &[book("b", "Suppliers", true)]).unwrap();
            let bob = put(&conn, mailbox, "bob", "Bob");
            rename(&conn, bob, "Robert");
            assert!(forget(&conn, 2).unwrap());
            let from = recorded.unwrap_or("mira@test.dev");
            assert_eq!(kept_from(&conn, bob).as_deref(), Some(from));

            let hers = SharersAccount {
                remote_name: Some("user2".into()),
                ..sharer("user2", "Mira Novak", "Mira@test.dev")
            };
            assert!(keep_others(&conn, 1, &[hers]).unwrap());
            let theirs = other(&conn, 1, "user2").unwrap().unwrap().id;
            put_books(&conn, theirs, &[book("b", "Suppliers", true)]).unwrap();
            assert_eq!(put(&conn, theirs, "bob", "Bob"), bob);
            assert_eq!(state(&conn, bob), ("Robert".into(), ContactSync::Conflict));
        }
    }

    #[test]
    fn a_contact_made_for_someone_goes_to_their_address_book() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        let destination = |shared_by: Option<i64>| {
            let new = NewContactsFor {
                account_id: 1,
                shared_by,
            };
            let destination = contact_entries::destination(&conn, new).unwrap();
            destination.unwrap().1
        };
        let made = |uid: &str, shared_by: Option<i64>| {
            let mut record = card(uid, uid).record().clone();
            (record.id, record.account_ids) = (0, vec![1]);
            record.details.shared_by = shared_by;
            let id = contact_entries::save(&conn, &record).unwrap();
            contact_entries::attach_new(&conn, &record, id).unwrap();
            found(&conn, id).unwrap().details.shared_by
        };
        let waiting = |contacts: i64| {
            pending_uploads(&conn, contacts, &[], 100, 1 << 20)
                .unwrap()
                .len()
        };
        assert_eq!(destination(None), "Personal");
        assert_eq!(made("ada", None), None);
        assert_eq!(destination(Some(theirs)), "Suppliers · Mira Novak");
        assert_eq!(made("bob", Some(theirs)), Some(theirs));
        assert_eq!((waiting(own), waiting(theirs)), (1, 1));
        // To the user's own once hers takes no more, or are gone.
        let suppliers = Book {
            may_write: false,
            ..book("b", "Suppliers", true)
        };
        put_books(&conn, theirs, &[suppliers]).unwrap();
        assert_eq!(destination(Some(theirs)), "Personal");
        assert_eq!(made("cyd", Some(theirs)), None);
        keep_others(&conn, 1, &[]).unwrap();
        assert_eq!(destination(Some(theirs)), "Personal");
        assert_eq!(made("dee", Some(theirs)), None);
        assert_eq!(waiting(own), 3);
    }

    /// Hers help to write to people, but the names the user gave them count.
    #[test]
    fn the_users_own_contacts_come_before_someone_elses() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        // A card in both has the same UID, and the same address.
        let miras = put(&conn, theirs, "bob", "Bob of Suppliers");
        let suggested = || {
            let suggestions = contacts::suggest(&conn, "bob", None, true, 10).unwrap();
            let [bob] = &suggestions[..] else {
                panic!("{suggestions:?}");
            };
            bob.name.clone().unwrap()
        };
        let address = ["bob@example.test".to_owned()];
        let saved = || contacts::saved_with_emails(&conn, 1, &address).unwrap()[&address[0]];
        let same_card = card("bob", "Bob");
        let same_address = Card::parse(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:new\r\nFN:Bob\r\nEMAIL:bob@example.test\r\nEND:VCARD\r\n",
        )
        .unwrap();
        // Each has the cards of an import that are to be theirs.
        let duplicates = |shared_by: Option<i64>| {
            let new = NewContactsFor {
                account_id: 1,
                shared_by,
            };
            let among = contact_entries::among(&conn, Some(new)).unwrap();
            [&same_card, &same_address]
                .map(|card| contact_entries::duplicate_of(&conn, card, among).unwrap())
        };
        assert_eq!((suggested(), saved()), ("Bob of Suppliers".into(), miras));
        assert_eq!(duplicates(Some(theirs)), [Some(miras); 2]);
        assert_eq!(duplicates(None), [None; 2]);
        let mine = put(&conn, own, "bob", "Bobby");
        assert_eq!((suggested(), saved()), ("Bobby".into(), mine));
        assert_eq!(duplicates(Some(theirs)), [Some(miras); 2]);
        assert_eq!(duplicates(None), [Some(mine); 2]);
    }

    /// The account's CardDAV server, which lists what others share among the
    /// user's own: `theirs` each by its path.
    fn over_carddav(conn: &Connection, theirs: &[(&str, &str)]) {
        let config = carddav::CardDavConfig {
            account_id: 1,
            kind: crate::models::CardDavKind::Generic,
            base_url: "https://dav.test.dev/".into(),
            username: "me@test.dev".into(),
            principal_url: None,
            home_set_url: "https://dav.test.dev/card/me%40test.dev/".into(),
            enabled: true,
            last_error: None,
        };
        let book = |path: &str, name: &str, shared: bool| DiscoveredAddressBook {
            url: format!("https://dav.test.dev/card/{path}/"),
            display_name: Some(name.into()),
            read_only: false,
            shared,
        };
        let mut books = vec![book("me%40test.dev/default", "Personal", false)];
        books.extend(theirs.iter().map(|(path, name)| book(path, name, true)));
        carddav::save_discovery(conn, &config, &books, &[], true).unwrap();
        for book in carddav::list_addressbooks(conn, Some(1)).unwrap() {
            // The same card in each, and one of its own.
            let name = book.display_name.unwrap();
            let (uid, name) = (format!("only-{name}"), format!("in {name}"));
            for (uid, name) in [("both", "both"), (uid.as_str(), name.as_str())] {
                let href = format!("{}{uid}.vcf", book.url);
                carddav::apply_remote(conn, book.id, &href, Some("v1"), &card(uid, name)).unwrap();
            }
        }
    }

    /// Whoever deletes a contact is told when it goes for others too.
    #[test]
    fn a_contact_tells_whether_others_share_its_address_book() {
        let conn = testutil::conn();
        let (own, theirs) = with_miras(&conn);
        // The mailbox team@test.dev is open here.
        add_account(&conn, 2, "team@test.dev");
        conn.execute(
            "UPDATE accounts SET settings_json = json_set(settings_json,
                 '$.connection.oauthLoginEmail', 'me@test.dev') WHERE id = 2",
            [],
        )
        .unwrap();
        let team = open(&conn, 2, "team").unwrap().id;
        put_books(&conn, team, &[book("b", "Team", true)]).unwrap();
        let here = contact_entries::store(&conn, None, &card("dan", "Dan")).unwrap();
        let shared = |id: i64| found(&conn, id).unwrap().details.shared_in;
        // The contact that an import for each finds the card to be already.
        let duplicates = |uid: &str| {
            [
                None,
                Some((1, None)),
                Some((1, Some(theirs))),
                Some((2, None)),
            ]
            .map(|new| {
                let new = new.map(|(account_id, shared_by)| NewContactsFor {
                    account_id,
                    shared_by,
                });
                let among = contact_entries::among(&conn, new).unwrap();
                contact_entries::duplicate_of(&conn, &card(uid, uid), among).unwrap()
            })
        };
        let by_jmap = [(own, "ada"), (theirs, "bob"), (team, "cyd")]
            .map(|(contacts, uid)| shared(put(&conn, contacts, uid, uid)));
        assert_eq!(by_jmap, [false, true, true]);
        assert!(!shared(here));
        assert_eq!(duplicates("dan"), [Some(here), Some(here), None, None]);
        let [mine, miras, teams] = [(own, "ada"), (theirs, "bob"), (team, "cyd")]
            .map(|(contacts, uid)| entry(&conn, contacts, uid));
        assert_eq!(duplicates("ada"), [mine, mine, None, None]);
        assert_eq!(duplicates("bob"), [None, None, miras, None]);
        assert_eq!(duplicates("cyd"), [None, None, None, teams]);

        give_way(&conn, 1).unwrap();
        over_carddav(&conn, &[("mira%40test.dev/default", "Suppliers")]);
        let [personal, suppliers] =
            ["in Personal", "in Suppliers"].map(|name| entry_named(&conn, name).unwrap());
        assert_eq!([personal, suppliers].map(shared), [false, true]);
        let uid: String = conn
            .query_row(
                "SELECT uid FROM contact_entries WHERE id = ?1",
                [suppliers],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(duplicates(&uid)[1], None);
        // Once the account's new contacts go there.
        conn.execute("UPDATE carddav_addressbooks SET is_default = shared_in", [])
            .unwrap();
        assert_eq!(duplicates(&uid)[1], Some(suppliers));
    }

    /// What an entry was kept from.
    fn kept_from(conn: &Connection, id: i64) -> Option<String> {
        conn.query_row(
            "SELECT detached_from FROM contact_entries WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// The entry named so.
    fn entry_named(conn: &Connection, name: &str) -> Option<i64> {
        conn.query_row(
            "SELECT id FROM contact_entries WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn a_switch_from_carddav_hands_over_what_others_share() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        // The mailbox team@test.dev is open here.
        add_account(&conn, 2, "team@test.dev");
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = 'https://dav.test.dev/';
             UPDATE accounts SET settings_json = json_set(settings_json,
                 '$.connection.oauthLoginEmail', 'me@test.dev') WHERE id = 2;",
        )
        .unwrap();
        let own = open(&conn, 1, "remote").unwrap().id;
        give_way(&conn, 1).unwrap();
        over_carddav(
            &conn,
            &[
                ("mira%40test.dev/default", "Suppliers"),
                ("team%40test.dev/default", "Team"),
                ("gone%40test.dev/default", "Gone"),
            ],
        );
        rename(&conn, entry_named(&conn, "in Gone").unwrap(), "Changed");
        carddav::disconnect(&conn, 1).unwrap();
        let url = |owner: &str| format!("https://dav.test.dev/card/{owner}%40test.dev/default/");
        let carried = others_carried(&conn, 1).unwrap();
        let expected = [("mira", "Suppliers"), ("team", "Team"), ("gone", "Gone")];
        let expected = expected.map(|(owner, name)| Carried {
            url: url(owner),
            name: name.into(),
        });
        assert_eq!(carried, expected);
        let of = |name: &str| kept_from(&conn, entry_named(&conn, name).unwrap());
        assert_eq!(of("in Personal").as_deref(), Some("me@test.dev"));
        for (owner, name) in [("mira", "in Suppliers"), ("team", "in Team")] {
            assert_eq!(of(name), Some(url(owner)));
        }

        // Her cards take over hers, each its own.
        let hers = |uid: &str| {
            conn.query_row(
                "SELECT id FROM contact_entries WHERE uid = ?1 AND detached_from = ?2",
                params![uid, url("mira")],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        let both = hers("both");
        keep_others(&conn, 1, &[mira()]).unwrap();
        let theirs = other(&conn, 1, "m").unwrap().unwrap().id;
        put_books(&conn, theirs, &[book("b", "Suppliers", true)]).unwrap();
        assert_eq!(put(&conn, theirs, "both", "both, later"), both);
        assert_eq!(
            state(&conn, both),
            ("both, later".into(), ContactSync::Synced)
        );
        put_books(&conn, own, &[book("b", "Personal", true)]).unwrap();
        assert_ne!(put(&conn, own, "both", "both"), both);
        // The rest stays while the address book waits to be turned on again.
        // Once it is, or stays off, it is left over, for a listing of all of
        // hers to drop.
        let left = |account: i64, owner: &str| left_over(&conn, account, Some(owner)).unwrap();
        assert!(left(1, "mira@test.dev").is_empty());
        assert!(!drop_kept_from(&conn, &url("mira")).unwrap());
        keep_carried(&conn, 1, &[]).unwrap();
        assert!(!settle_carried(&conn, 1, &url("mira")).unwrap());
        assert!(entry_named(&conn, "in Suppliers").is_some());
        assert_eq!(left(1, "mira@test.dev"), [url("mira")]);
        assert!(drop_kept_from(&conn, &url("mira")).unwrap());
        assert!(left(1, "mira@test.dev").is_empty());
        assert_eq!(entry_named(&conn, "in Suppliers"), None);
        // A mailbox's is for its own sync, and goes with the mailbox.
        let team = open(&conn, 2, "t").unwrap().id;
        set_remote_name(&conn, team, "team@test.dev").unwrap();
        assert!(!settle_carried(&conn, 1, &url("team")).unwrap());
        assert_eq!(left(2, "team@test.dev"), [url("team")]);
        assert!(forget(&conn, 2).unwrap());
        assert_eq!(entry_named(&conn, "in Team"), None);
        // What no one shares any more goes at once, but for changes made here.
        let gone = page(&conn, None).records.len();
        assert!(settle_carried(&conn, 1, &url("gone")).unwrap());
        assert!(!settle_carried(&conn, 1, &url("gone")).unwrap());
        assert_eq!(page(&conn, None).records.len(), gone - 1);
        let changed = entry_named(&conn, "Changed").unwrap();
        assert_eq!(state(&conn, changed).1, ContactSync::Detached);
        // For those alone nothing is listed again.
        assert!(left(1, "gone@test.dev").is_empty());
    }

    /// Two accounts on one server that someone shares with have hers at the
    /// same address. What was kept from it stays while either waits for it. On
    /// another server it would be someone else's.
    #[test]
    fn what_a_switch_kept_waits_for_every_account() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        add_account(&conn, 2, "other@test.dev");
        let on = |account: i64, url: &str| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = ?2 WHERE id = ?1",
                params![account, url],
            )
            .unwrap();
        };
        for (account, remote) in [(1, "mine"), (2, "other")] {
            on(account, "https://dav.test.dev/");
            open(&conn, account, remote).unwrap();
        }
        give_way(&conn, 1).unwrap();
        over_carddav(&conn, &[("mira%40test.dev/default", "Suppliers")]);
        carddav::disconnect(&conn, 1).unwrap();
        keep_others(&conn, 2, &[mira()]).unwrap();
        let url = "https://dav.test.dev/card/mira%40test.dev/default/";
        let left = |account: i64| left_over(&conn, account, Some("mira@test.dev")).unwrap();
        assert!(left(2).is_empty());
        remove_other(&conn, other(&conn, 2, "m").unwrap().unwrap().id).unwrap();
        assert!(!settle_carried(&conn, 2, url).unwrap());
        assert!(entry_named(&conn, "in Suppliers").is_some());

        keep_carried(&conn, 1, &[]).unwrap();
        assert_eq!([left(1), left(2)], [[url], [url]]);

        // While both accounts have Mira's, it is for the one that has yet to
        // list them, and the rest goes with the next listing of either.
        for account in [1, 2] {
            keep_others(&conn, account, &[mira()]).unwrap();
        }
        let hers = |account: i64| other(&conn, account, "m").unwrap().unwrap().id;
        set_card_state(&conn, hers(2), Some("s1")).unwrap();
        assert!(left(2).is_empty());
        assert_eq!(left(1), [url]);
        set_card_state(&conn, hers(1), Some("s1")).unwrap();
        assert_eq!(left(2), [url]);

        on(2, "https://mail.elsewhere.test/");
        assert!(left(2).is_empty());
        set_card_state(&conn, hers(2), None).unwrap();
        assert_eq!(left(1), [url]);
        forget_other(&conn, hers(1)).unwrap();
        assert!(settle_carried(&conn, 1, url).unwrap());
        assert_eq!(entry_named(&conn, "in Suppliers"), None);
    }

    /// CardDAV may be back before the cards took over what its switch kept. It
    /// has those contacts again then, and those of a mailbox opened here too.
    #[test]
    fn carddav_takes_back_what_a_switch_kept() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        add_account(&conn, 2, "clients@test.dev");
        testutil::share_account(&conn, 2);
        let on = "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = 'https://dav.test.dev/'";
        conn.execute(on, []).unwrap();
        open(&conn, 1, "remote").unwrap();
        give_way(&conn, 1).unwrap();
        let theirs = [
            ("mira%40test.dev/default", "Suppliers"),
            ("team%40test.dev/default", "Team"),
        ];
        over_carddav(&conn, &theirs);
        let here = || {
            let all = "SELECT id, name, detached_from IS NULL FROM contact_entries ORDER BY id";
            conn.prepare(all)
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<(i64, String, bool)>>>()
                .unwrap()
        };
        let before = here();
        assert_eq!(before.len(), 6);

        carddav::disconnect(&conn, 1).unwrap();
        keep_others(&conn, 1, &[mira()]).unwrap();
        let team = open(&conn, 2, "t").unwrap().id;
        set_remote_name(&conn, team, "team@test.dev").unwrap();
        keep_carried(&conn, 1, &[]).unwrap();
        for account in [2, 1] {
            give_way(&conn, account).unwrap();
        }
        over_carddav(&conn, &theirs);
        assert_eq!(here(), before);
    }

    /// Whoever shares them may open here before their cards came after the
    /// switch. What it kept is for theirs then, by whatever address they have
    /// here.
    #[test]
    fn an_account_that_opens_has_what_a_switch_kept() {
        for shared in [false, true] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            add_account(&conn, 2, "mira@home.test");
            if shared {
                testutil::share_account(&conn, 2);
            }
            let on =
                "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = 'https://dav.test.dev/'";
            conn.execute(on, []).unwrap();
            open(&conn, 1, "remote").unwrap();
            give_way(&conn, 1).unwrap();
            over_carddav(&conn, &[("mira%40test.dev/default", "Suppliers")]);
            carddav::disconnect(&conn, 1).unwrap();
            keep_others(&conn, 1, &[mira()]).unwrap();
            keep_carried(&conn, 1, &[]).unwrap();
            let before = entry_named(&conn, "in Suppliers").unwrap();
            let uid: String = conn
                .query_row(
                    "SELECT uid FROM contact_entries WHERE id = ?1",
                    [before],
                    |row| row.get(0),
                )
                .unwrap();

            let hers = open(&conn, 2, "m").unwrap();
            assert!(others(&conn, 1).unwrap().is_empty());
            let name = shared.then_some("mira@test.dev");
            assert_eq!(hers.remote_name.as_deref(), name);
            put_books(&conn, hers.id, &[book("b", "Suppliers", true)]).unwrap();
            assert_eq!(put(&conn, hers.id, &uid, "in Suppliers, later"), before);
            let (name, sync) = state(&conn, before);
            assert_eq!(
                (name.as_str(), sync),
                ("in Suppliers, later", ContactSync::Synced)
            );
            // A mailbox's goes with the end of its listing otherwise, and the
            // user's own stays on this device.
            let rest = left_over(&conn, 2, Some("mira@test.dev")).unwrap();
            assert_eq!(rest.len(), usize::from(shared));
            let kept =
                "SELECT count(*) FROM contact_entries WHERE detached_from = 'mira@home.test'";
            let kept: i64 = conn.query_row(kept, [], |row| row.get(0)).unwrap();
            assert_eq!(kept, i64::from(!shared));
        }
    }

    /// A server without JMAP contacts brings none of them back, and neither
    /// does one that isn't theirs, so they stay as the account's own do. A
    /// shared mailbox never has what others share with the user.
    #[test]
    fn disconnecting_carddav_alone_keeps_what_others_shared() {
        for (offered_at, in_mailbox) in [
            (None, false),
            (Some("https://mail.test.dev/"), false),
            (Some("https://dav.test.dev/"), true),
        ] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            if in_mailbox {
                testutil::share_account(&conn, 1);
            }
            if let Some(url) = offered_at {
                conn.execute("UPDATE accounts SET jmap_url = ?1", [url])
                    .unwrap();
                open(&conn, 1, "remote").unwrap();
                give_way(&conn, 1).unwrap();
            }
            over_carddav(&conn, &[("mira%40test.dev/default", "Suppliers")]);
            carddav::disconnect(&conn, 1).unwrap();
            assert!(others_carried(&conn, 1).unwrap().is_empty());
            let suppliers = entry_named(&conn, "in Suppliers").unwrap();
            assert_eq!(kept_from(&conn, suppliers).as_deref(), Some("me@test.dev"));
        }
    }
}
