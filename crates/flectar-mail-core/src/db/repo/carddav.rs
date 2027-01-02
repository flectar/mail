//! CardDAV connection, address-book, and remote-object persistence.

use super::contact_entries;
use super::jmap_contacts::Carried;
use crate::caldav::{discovery::belongs_to, lies_in};
use crate::carddav::discovery::DiscoveredAddressBook;
use crate::carddav::vcard::{self, Card};
use crate::error::{CoreError, Result};
use crate::models::{AddressBook, CardDavConnection, CardDavKind, ContactName};
use rusqlite::{Connection, OptionalExtension, Row, params};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardDavConfig {
    pub account_id: i64,
    pub kind: CardDavKind,
    pub base_url: String,
    pub username: String,
    pub principal_url: Option<String>,
    pub home_set_url: String,
    pub enabled: bool,
    pub last_error: Option<String>,
}

/// A local change waiting to upload: a deletion, or the entry's document.
#[derive(Debug, Clone)]
pub struct PendingUpload {
    pub id: i64,
    pub addressbook_id: i64,
    pub href: String,
    pub etag: Option<String>,
    pub remote_exists: bool,
    pub deleted: bool,
    pub revision: i64,
    pub document: Option<String>,
    /// The name parts changed here since the last upload
    /// (`ContactName::changes`), the only ones Outlook is sent.
    pub name_changes: u8,
}

/// The connection kind stored in column `index`.
fn kind_column(row: &Row<'_>, index: usize) -> rusqlite::Result<CardDavKind> {
    let value = row.get::<_, String>(index)?;
    CardDavKind::parse(&value).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            format!("unknown CardDAV connection kind {value}").into(),
        )
    })
}

fn config_row(row: &Row<'_>) -> rusqlite::Result<CardDavConfig> {
    Ok(CardDavConfig {
        account_id: row.get(0)?,
        base_url: row.get(1)?,
        username: row.get(2)?,
        principal_url: row.get(3)?,
        home_set_url: row.get(4)?,
        enabled: row.get::<_, i64>(5)? != 0,
        last_error: row.get(6)?,
        kind: kind_column(row, 7)?,
    })
}

fn book_row(row: &Row<'_>) -> rusqlite::Result<AddressBook> {
    Ok(AddressBook {
        id: row.get(0)?,
        account_id: row.get(1)?,
        url: row.get(2)?,
        display_name: row.get(3)?,
        read_only: row.get::<_, i64>(4)? != 0,
        enabled: row.get::<_, i64>(5)? != 0,
        is_default: row.get::<_, i64>(6)? != 0,
        last_synced_at: row.get(7)?,
    })
}

fn pending_upload_row(row: &Row<'_>) -> rusqlite::Result<PendingUpload> {
    Ok(PendingUpload {
        id: row.get(0)?,
        addressbook_id: row.get(1)?,
        href: row.get(2)?,
        etag: row.get(3)?,
        remote_exists: row.get(4)?,
        deleted: row.get(5)?,
        revision: row.get(6)?,
        document: row.get(7)?,
        name_changes: row.get(8)?,
    })
}

pub fn upsert_config(conn: &Connection, cfg: &CardDavConfig) -> Result<()> {
    conn.execute(
        "INSERT INTO carddav_config
           (account_id,base_url,username,principal_url,home_set_url,enabled,last_error,kind)
         VALUES (?1,?2,?3,?4,?5,?6,NULL,?7)
         ON CONFLICT(account_id) DO UPDATE SET base_url=excluded.base_url,
           username=excluded.username, principal_url=excluded.principal_url,
           home_set_url=excluded.home_set_url, enabled=excluded.enabled, last_error=NULL,
           kind=excluded.kind",
        params![
            cfg.account_id,
            cfg.base_url,
            cfg.username,
            cfg.principal_url,
            cfg.home_set_url,
            cfg.enabled as i64,
            cfg.kind.as_str()
        ],
    )?;
    Ok(())
}

pub fn get_config(conn: &Connection, account_id: i64) -> Result<Option<CardDavConfig>> {
    conn.query_row(
        "SELECT account_id,base_url,username,principal_url,home_set_url,enabled,last_error,kind
         FROM carddav_config WHERE account_id=?1",
        [account_id],
        config_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn enabled_configs(conn: &Connection) -> Result<Vec<CardDavConfig>> {
    let mut stmt = conn.prepare(
        "SELECT account_id,base_url,username,principal_url,home_set_url,enabled,last_error,kind
         FROM carddav_config WHERE enabled=1 ORDER BY account_id",
    )?;
    Ok(stmt
        .query_map([], config_row)?
        .collect::<rusqlite::Result<_>>()?)
}

/// The CardDAV servers whose address books of a user sync here, each by its
/// address and the name it is signed in to with. One address book's own
/// address brings none of the user's others, and names no principal.
pub fn sign_ins(conn: &Connection) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare(
            "SELECT base_url,username FROM carddav_config
             WHERE kind='generic' AND principal_url IS NOT NULL ORDER BY account_id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn list_connections(conn: &Connection) -> Result<Vec<CardDavConnection>> {
    let mut stmt = conn.prepare(
        "SELECT account_id,base_url,username,enabled,last_error,kind
         FROM carddav_config ORDER BY account_id",
    )?;
    Ok(stmt
        .query_map([], |row| {
            Ok(CardDavConnection {
                account_id: row.get(0)?,
                kind: kind_column(row, 5)?,
                base_url: row.get(1)?,
                username: row.get(2)?,
                enabled: row.get::<_, i64>(3)? != 0,
                last_error: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn set_enabled(conn: &Connection, account_id: i64, enabled: bool) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE carddav_config SET enabled=?2,last_error=NULL WHERE account_id=?1",
        params![account_id, enabled as i64],
    )? > 0)
}

pub fn set_error(conn: &Connection, account_id: i64, error: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE carddav_config SET last_error=?2 WHERE account_id=?1",
        params![account_id, error],
    )?;
    Ok(())
}

/// Forget an account's CardDAV connection. Deleting its address books keeps
/// their contacts on this device (see migration 13).
pub fn disconnect(conn: &Connection, account_id: i64) -> Result<()> {
    note_kept_contacts(conn, account_id)?;
    leave_shared_to_jmap(conn, account_id)?;
    conn.execute(
        "DELETE FROM carddav_addressbooks WHERE account_id=?1",
        [account_id],
    )?;
    conn.execute(
        "DELETE FROM carddav_config WHERE account_id=?1",
        [account_id],
    )?;
    Ok(())
}

/// Note on the contacts in an account's address books, which stay on this
/// device when the books go, the account they were kept from, by its address,
/// and their revisions then: a book of that account, even one added back
/// under a new id, may link them again (see [`apply_remote`]), and so may its
/// JMAP cards, which take over those that didn't change here since. Those in
/// a book of a shared mailbox that the account opens were kept from the
/// mailbox, whose cards go with it once it is no longer shared: they must
/// take over none of the account's own. Not a trigger on the address books,
/// since one that reads `accounts` stops a later step from rebuilding
/// `accounts` the way SQLite documents, as migrations 15 and 23 did.
pub(super) fn note_kept_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE contact_entries SET detached_from=(SELECT email FROM accounts WHERE id=?1),
           detached_revision=revision
         WHERE id IN (SELECT o.entry_id FROM carddav_objects o
                      JOIN carddav_addressbooks b ON b.id=o.addressbook_id
                      WHERE b.account_id=?1)",
        [account_id],
    )?;
    // Accounts that don't read, as those a start over removes, tell of no
    // mailbox. They still have to go.
    for (book, mailbox) in books_of_mailboxes(conn, account_id).unwrap_or_default() {
        conn.execute(
            "UPDATE contact_entries SET detached_from=?2
             WHERE id IN (SELECT entry_id FROM carddav_objects WHERE addressbook_id=?1)",
            params![book, mailbox],
        )?;
    }
    Ok(())
}

/// Hands the address books that others share with the account over to its
/// JMAP server, when that offers contacts and so syncs them from now on. It
/// has them apart from the account's own, by whose they are, so their
/// contacts are kept from the address of each (see
/// [`super::jmap_contacts::carry`]). One on another server isn't the JMAP
/// server's to show, and its contacts stay on this device as the account's
/// own do. So do all that a shared mailbox had: what others share comes with
/// the account that opens it.
fn leave_shared_to_jmap(conn: &Connection, account_id: i64) -> Result<()> {
    let account = super::accounts::get_config(conn, account_id)?;
    let Some(account) = account.filter(|account| !account.is_shared_mailbox()) else {
        return Ok(());
    };
    let shared = conn
        .prepare(
            "SELECT id,url,COALESCE(display_name,'') FROM carddav_addressbooks
             WHERE account_id=?1 AND shared_in=1 ORDER BY id",
        )?
        .query_map([account_id], |row| {
            let book = Carried {
                url: row.get(1)?,
                name: row.get(2)?,
            };
            Ok((row.get::<_, i64>(0)?, book))
        })?
        .filter(|row| match row {
            Ok((_, book)) => crate::same_origin(&book.url, &account.jmap_url),
            Err(_) => true,
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let books: Vec<Carried> = shared.iter().map(|(_, book)| book.clone()).collect();
    if books.is_empty() || !super::jmap_contacts::carry(conn, account_id, &books)? {
        return Ok(());
    }
    for (id, book) in shared {
        conn.execute(
            "UPDATE contact_entries SET detached_from=?2
             WHERE id IN (SELECT entry_id FROM carddav_objects WHERE addressbook_id=?1)",
            params![id, book.url],
        )?;
    }
    Ok(())
}

/// The account's address books that belong to a shared mailbox it opens, each
/// with the mailbox's address.
fn books_of_mailboxes(conn: &Connection, account_id: i64) -> Result<Vec<(i64, String)>> {
    let Some(account) = super::accounts::get_config(conn, account_id)? else {
        return Ok(Vec::new());
    };
    let books = list_addressbooks(conn, Some(account_id))?;
    let mut found = Vec::new();
    for mailbox in super::accounts::shared_mailboxes_of(conn, &account)? {
        let owner = [mailbox.email];
        for book in books.iter().filter(|book| belongs_to(&book.url, &owner)) {
            found.push((book.id, owner[0].clone()));
        }
    }
    Ok(found)
}

pub fn upsert_addressbook(
    conn: &Connection,
    account_id: i64,
    url: &str,
    display_name: Option<&str>,
    read_only: bool,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO carddav_addressbooks(account_id,url,display_name,read_only)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(account_id,url) DO UPDATE SET display_name=excluded.display_name,
           read_only=excluded.read_only,available=1",
        params![account_id, url, display_name, read_only as i64],
    )?;
    conn.query_row(
        "SELECT id FROM carddav_addressbooks WHERE account_id=?1 AND url=?2",
        params![account_id, url],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

/// Mark missing collections unavailable while retaining documents and pending
/// work. Those in one of the home sets `unread` stay as they are.
pub fn retain_addressbooks(
    conn: &Connection,
    account_id: i64,
    urls: &std::collections::HashSet<String>,
    unread: &[String],
) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id,url FROM carddav_addressbooks WHERE account_id=?1")?;
    let books = stmt
        .query_map([account_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, url) in books {
        let listed = urls.contains(&url);
        if !listed && unread.iter().any(|home| lies_in(&url, home)) {
            continue;
        }
        conn.execute(
            "UPDATE carddav_addressbooks SET available=?2 WHERE id=?1",
            params![id, listed],
        )?;
    }
    Ok(())
}

/// Make `addressbook_id` the account's default when it has none that takes
/// contacts. One that is only unavailable now stays the default.
pub fn ensure_default(conn: &Connection, account_id: i64, addressbook_id: i64) -> Result<()> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM carddav_addressbooks WHERE account_id=?1 AND is_default=1 AND read_only=0",
        [account_id],
        |r| r.get(0),
    )?;
    if count == 0 {
        conn.execute(
            "UPDATE carddav_addressbooks SET is_default=0 WHERE account_id=?1",
            [account_id],
        )?;
        conn.execute(
            "UPDATE carddav_addressbooks SET is_default=(id=?2) WHERE account_id=?1",
            params![account_id, addressbook_id],
        )?;
    }
    Ok(())
}

/// Save an account's connection with the address books just discovered on
/// it. Books the server no longer lists keep their contacts but stop being
/// available, but for those in the home sets `unread`, which didn't say what
/// they have. The first of the user's own that takes contacts becomes the
/// default when there is none, or when that is in the home set the
/// connection kept before the server said which is the user's, `is_own`: the
/// user could choose only among those there.
pub fn save_discovery(
    conn: &Connection,
    config: &CardDavConfig,
    books: &[DiscoveredAddressBook],
    unread: &[String],
    is_own: bool,
) -> Result<()> {
    // Check inside the same transaction. A different provider may have
    // connected while discovery or a browser consent prompt was in flight.
    let before = get_config(conn, config.account_id)?;
    if before.as_ref().is_some_and(|old| old.kind != config.kind) {
        return Err(CoreError::Other(
            "Disconnect the current contacts provider first".into(),
        ));
    }
    upsert_config(conn, config)?;
    let mut first = None;
    for book in books {
        let id = upsert_addressbook(
            conn,
            config.account_id,
            &book.url,
            book.display_name.as_deref(),
            book.read_only,
        )?;
        conn.execute(
            "UPDATE carddav_addressbooks SET shared_in=?2 WHERE id=?1",
            params![id, book.shared],
        )?;
        if !book.shared && !book.read_only && lies_in(&book.url, &config.home_set_url) {
            first.get_or_insert(id);
        }
    }
    let urls = books
        .iter()
        .map(|book| book.url.clone())
        .collect::<std::collections::HashSet<_>>();
    retain_addressbooks(conn, config.account_id, &urls, unread)?;
    if let Some(before) = before.filter(|before| is_own || before.base_url != config.base_url) {
        let leaves = list_addressbooks(conn, Some(config.account_id))?
            .iter()
            .any(|book| {
                book.is_default
                    && lies_in(&book.url, &before.home_set_url)
                    && !lies_in(&book.url, &config.home_set_url)
            });
        if leaves {
            conn.execute(
                "UPDATE carddav_addressbooks SET is_default=0 WHERE account_id=?1",
                [config.account_id],
            )?;
        }
    }
    if let Some(id) = first {
        ensure_default(conn, config.account_id, id)?;
    }
    Ok(())
}

pub fn list_addressbooks(conn: &Connection, account_id: Option<i64>) -> Result<Vec<AddressBook>> {
    let sql = if account_id.is_some() {
        "SELECT id,account_id,url,display_name,read_only,(enabled=1 AND available=1),is_default,last_synced_at
         FROM carddav_addressbooks WHERE account_id=?1 ORDER BY is_default DESC,display_name COLLATE NOCASE,id"
    } else {
        "SELECT id,account_id,url,display_name,read_only,(enabled=1 AND available=1),is_default,last_synced_at
         FROM carddav_addressbooks ORDER BY account_id,is_default DESC,display_name COLLATE NOCASE,id"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = match account_id {
        Some(id) => stmt
            .query_map([id], book_row)?
            .collect::<rusqlite::Result<_>>()?,
        None => stmt
            .query_map([], book_row)?
            .collect::<rusqlite::Result<_>>()?,
    };
    Ok(rows)
}

pub fn sync_state(conn: &Connection, id: i64) -> Result<(Option<String>, Option<String>)> {
    conn.query_row(
        "SELECT ctag,sync_token FROM carddav_addressbooks WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(Into::into)
}

pub fn set_sync_state(
    conn: &Connection,
    id: i64,
    ctag: Option<&str>,
    token: Option<&str>,
    at: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE carddav_addressbooks SET ctag=?2,sync_token=?3,last_synced_at=?4 WHERE id=?1",
        params![id, ctag, token, at],
    )?;
    Ok(())
}

pub fn object_etags(conn: &Connection, book_id: i64) -> Result<Vec<(String, Option<String>)>> {
    // A resource that failed to import has no usable ETag, so it is
    // downloaded again.
    let mut stmt = conn.prepare(
        "SELECT href,CASE WHEN last_error IS NULL THEN etag END FROM carddav_objects
         WHERE addressbook_id=?1 AND remote_exists=1",
    )?;
    Ok(stmt
        .query_map([book_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn has_failed_resources(conn: &Connection, book_id: i64) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM carddav_objects WHERE addressbook_id=?1 AND last_error IS NOT NULL)",
        [book_id],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

/// Local changes ready to upload to an account's writable, reachable address
/// books. Conflicts and failed resources wait for the user or the server.
pub fn pending_uploads(conn: &Connection, account_id: i64) -> Result<Vec<PendingUpload>> {
    let mut stmt = conn.prepare(
        "SELECT o.id,o.addressbook_id,o.href,o.etag,o.remote_exists,o.deleted,o.revision,e.document,
                o.graph_name_changes
         FROM carddav_objects o
         JOIN carddav_addressbooks b ON b.id=o.addressbook_id
         LEFT JOIN contact_entries e ON e.id=o.entry_id
         WHERE b.account_id=?1 AND b.enabled=1 AND b.available=1 AND b.read_only=0
           AND o.dirty=1 AND o.last_error IS NULL AND o.conflict_vcard IS NULL
           AND o.conflict_deleted=0 AND o.graph_refused IS NULL AND o.graph_create_id IS NULL
         ORDER BY o.id",
    )?;
    Ok(stmt
        .query_map([account_id], pending_upload_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn addressbook_url(conn: &Connection, id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT url FROM carddav_addressbooks WHERE id=?1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn mark_addressbook_read_only(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE carddav_addressbooks SET read_only=1 WHERE id=?1",
        [id],
    )?;
    Ok(())
}

fn bump_entry_revision(conn: &Connection, entry: Option<i64>) -> Result<()> {
    if let Some(entry) = entry {
        conn.execute(
            "UPDATE contact_entries SET revision=revision+1 WHERE id=?1",
            [entry],
        )?;
    }
    Ok(())
}

/// A contact saved on this device when this account previously disconnected,
/// or rather one kept from the shared mailbox, or from whoever else, that the
/// book belongs to by its address (see [`belongs_to`]), also once the mailbox
/// is gone from this device, or one kept from this very book.
pub(super) fn kept_contact(
    conn: &Connection,
    book_id: i64,
    uid: &str,
) -> Result<Option<(i64, String)>> {
    let mut statement = conn.prepare_cached(
        "SELECT e.id,e.document,e.detached_from,b.url,
                e.detached_from=a.email COLLATE NOCASE
         FROM contact_entries e
         JOIN carddav_addressbooks b ON b.id=?2
         JOIN accounts a ON a.id=b.account_id
         WHERE e.uid=?1 AND e.detached_from IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM carddav_objects o WHERE o.entry_id=e.id)
         ORDER BY e.id",
    )?;
    let mut rows = statement.query(params![uid, book_id])?;
    let mut from_the_account = None;
    while let Some(row) = rows.next()? {
        let entry = (row.get(0)?, row.get(1)?);
        // On Cyrus the address of a shared book names the account as well.
        if row.get(4)? {
            from_the_account.get_or_insert(entry);
            continue;
        }
        let (kept_from, book): (String, String) = (row.get(2)?, row.get(3)?);
        if kept_from == book || belongs_to(&book, &[kept_from]) {
            return Ok(Some(entry));
        }
    }
    Ok(from_the_account)
}

/// Apply the server's version of a resource. A pending local change is never
/// overwritten: an ETag already seen keeps it, the server returning the
/// pending document acknowledges it, and anything else becomes a conflict.
/// A new resource whose UID matches a contact kept on this device after its
/// address book was removed is linked to that contact again, when the book
/// belongs to the account it was kept from (see [`note_kept_contacts`]). A
/// contact kept from another account, or made here, stays apart from it.
pub fn apply_remote(
    conn: &Connection,
    book_id: i64,
    href: &str,
    etag: Option<&str>,
    card: &Card,
) -> Result<()> {
    struct Existing {
        id: i64,
        entry: Option<i64>,
        dirty: bool,
        deleted: bool,
        etag: Option<String>,
        conflict_etag: Option<String>,
        document: Option<String>,
    }
    let existing = conn
        .query_row(
            "SELECT o.id,o.entry_id,o.dirty,o.deleted,o.etag,o.conflict_etag,e.document
             FROM carddav_objects o LEFT JOIN contact_entries e ON e.id=o.entry_id
             WHERE o.addressbook_id=?1 AND o.href=?2",
            params![book_id, href],
            |r| {
                Ok(Existing {
                    id: r.get(0)?,
                    entry: r.get(1)?,
                    dirty: r.get(2)?,
                    deleted: r.get(3)?,
                    etag: r.get(4)?,
                    conflict_etag: r.get(5)?,
                    document: r.get(6)?,
                })
            },
        )
        .optional()?;
    // A pending deletion of a resource that never had an entry has nothing
    // to show in a conflict, so the server's version is imported instead.
    if let Some(object) = existing
        .as_ref()
        .filter(|object| object.dirty && object.entry.is_some())
    {
        // The server answered for this resource, so an earlier download
        // error no longer applies.
        if etag.is_some()
            && (object.etag.as_deref() == etag || object.conflict_etag.as_deref() == etag)
        {
            conn.execute(
                "UPDATE carddav_objects SET last_error=NULL WHERE id=?1",
                [object.id],
            )?;
            return Ok(());
        }
        if !object.deleted
            && object
                .document
                .as_deref()
                .is_some_and(|document| vcard::equivalent(document, card.document()))
        {
            // The upload succeeded but its response was lost.
            conn.execute(
                "UPDATE carddav_objects SET etag=?2,dirty=0,remote_exists=1,last_error=NULL,
                   conflict_vcard=NULL,conflict_etag=NULL,conflict_deleted=0
                 WHERE id=?1",
                params![object.id, etag],
            )?;
            return Ok(());
        }
        conn.execute(
            "UPDATE carddav_objects SET conflict_vcard=?2,conflict_etag=?3,conflict_deleted=0,
               last_error=NULL
             WHERE id=?1",
            params![object.id, card.document(), etag],
        )?;
        return bump_entry_revision(conn, object.entry);
    }
    let kept = match (&existing, vcard::uid(card.document())) {
        (None, Some(uid)) => kept_contact(conn, book_id, &uid)?,
        _ => None,
    };
    if let Some((entry, document)) = &kept
        && !vcard::equivalent(document, card.document())
    {
        // Changed on this device while disconnected: keep both versions.
        conn.execute(
            "INSERT INTO carddav_objects(addressbook_id,entry_id,href,etag,dirty,revision,
               conflict_vcard,conflict_etag)
             VALUES (?1,?2,?3,?4,1,1,?5,?4)",
            params![book_id, entry, href, etag, card.document()],
        )?;
        conn.execute(
            "UPDATE contact_entries SET detached_unsynced=0,detached_from=NULL,
               detached_revision=NULL,revision=revision+1
             WHERE id=?1",
            [*entry],
        )?;
        return Ok(());
    }
    let entry = contact_entries::store(
        conn,
        existing
            .and_then(|object| object.entry)
            .or(kept.map(|(entry, _)| entry)),
        card,
    )?;
    conn.execute(
        "UPDATE contact_entries SET detached_unsynced=0,detached_from=NULL,detached_revision=NULL
         WHERE id=?1",
        [entry],
    )?;
    conn.execute(
        "INSERT INTO carddav_objects(addressbook_id,entry_id,href,etag) VALUES (?1,?2,?3,?4)
         ON CONFLICT(addressbook_id,href) DO UPDATE SET entry_id=excluded.entry_id,
           etag=excluded.etag,remote_exists=1,dirty=0,deleted=0,conflict_vcard=NULL,
           conflict_etag=NULL,conflict_deleted=0,last_error=NULL",
        params![book_id, entry, href, etag],
    )?;
    Ok(())
}

/// Record a resource that could not be imported; it is downloaded again on
/// the next sync. An entry it already had keeps its last good version.
pub fn record_resource_error(
    conn: &Connection,
    book_id: i64,
    href: &str,
    etag: Option<&str>,
    error: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO carddav_objects(addressbook_id,href,etag,last_error) VALUES (?1,?2,?3,?4)
         ON CONFLICT(addressbook_id,href) DO UPDATE SET last_error=excluded.last_error",
        params![book_id, href, etag, error],
    )?;
    Ok(())
}

/// The server no longer has a resource. A pending local edit turns this into
/// a conflict; otherwise the contact is removed.
pub fn remove_remote(conn: &Connection, book_id: i64, href: &str) -> Result<()> {
    let object = conn
        .query_row(
            "SELECT id,entry_id,dirty,deleted FROM carddav_objects WHERE addressbook_id=?1 AND href=?2",
            params![book_id, href],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    match object {
        Some((id, entry, true, false)) => {
            conn.execute(
                "UPDATE carddav_objects SET conflict_deleted=1,conflict_vcard=NULL,conflict_etag=NULL,
                   last_error=NULL
                 WHERE id=?1",
                [id],
            )?;
            bump_entry_revision(conn, entry)
        }
        Some((id, ..)) => forget_object(conn, id),
        None => Ok(()),
    }
}

/// Record a successful upload. `document` is what the server stored, which
/// may be a normalization of the upload. Pending work is cleared only when no
/// local change followed the uploaded revision.
pub fn acknowledge_upload(
    conn: &Connection,
    object_id: i64,
    revision: i64,
    etag: Option<&str>,
    document: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE carddav_objects SET etag=?3,remote_exists=1,
           dirty=CASE WHEN revision=?2 THEN 0 ELSE 1 END,
           last_error=CASE WHEN ?3 IS NULL THEN 'Server returned no ETag after saving; waiting to reconcile' END
         WHERE id=?1",
        params![object_id, revision, etag],
    )?;
    let current = conn
        .query_row(
            "SELECT e.id,e.document FROM carddav_objects o JOIN contact_entries e ON e.id=o.entry_id
             WHERE o.id=?1 AND o.revision=?2",
            params![object_id, revision],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((entry, stored)) = current
        && !vcard::equivalent(&stored, document)
        && let Ok(card) = Card::parse(document)
    {
        contact_entries::store(conn, Some(entry), &card)?;
    }
    Ok(())
}

/// File a resource the server just created under the address it gave it.
pub fn move_object(conn: &Connection, object_id: i64, href: &str) -> Result<()> {
    conn.execute(
        "UPDATE carddav_objects SET href=?2 WHERE id=?1",
        params![object_id, href],
    )?;
    Ok(())
}

/// Stop uploading a resource the server stored where this client can't
/// tell, so it's never created twice. The error makes the next sync list its
/// address book in full, which replaces it with the server's copy.
pub fn stop_upload(conn: &Connection, object_id: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE carddav_objects SET dirty=0,remote_exists=1,last_error=?2 WHERE id=?1",
        params![object_id, error],
    )?;
    Ok(())
}

/// Remove a resource and its contact after the server confirmed they are gone.
pub fn forget_object(conn: &Connection, object_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM contact_entries WHERE id=(SELECT entry_id FROM carddav_objects WHERE id=?1)",
        [object_id],
    )?;
    conn.execute("DELETE FROM carddav_objects WHERE id=?1", [object_id])?;
    Ok(())
}

/// The address book a contact made on this device goes to, with its URL and
/// its name: the account's default among those it syncs and may change, else
/// the first in the home set the connection keeps, the user's own.
pub fn new_contact_book(
    conn: &Connection,
    account_id: i64,
) -> Result<Option<(i64, String, Option<String>)>> {
    let home = get_config(conn, account_id)?
        .map(|config| config.home_set_url)
        .filter(|home| !home.is_empty());
    let mut statement = conn.prepare(
        "SELECT id,url,display_name,is_default FROM carddav_addressbooks
         WHERE account_id=?1 AND enabled=1 AND available=1 AND read_only=0
         ORDER BY is_default DESC,id",
    )?;
    let mut books = statement.query([account_id])?;
    while let Some(book) = books.next()? {
        let url: String = book.get(1)?;
        if book.get(3)? || home.as_ref().is_none_or(|home| lies_in(&url, home)) {
            return Ok(Some((book.get(0)?, url, book.get(2)?)));
        }
    }
    Ok(None)
}

/// Queue a local contact for upload to the account's default writable address
/// book. Returns false when the account has none.
pub fn attach_new_contact(conn: &Connection, account_id: i64, entry_id: i64) -> Result<bool> {
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM carddav_objects WHERE entry_id=?1)",
        [entry_id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    let Some((book, url, _)) = new_contact_book(conn, account_id)? else {
        return Ok(false);
    };
    let document: String = conn.query_row(
        "SELECT document FROM contact_entries WHERE id=?1",
        [entry_id],
        |r| r.get(0),
    )?;
    let uid =
        vcard::uid(&document).ok_or_else(|| CoreError::CardDav("contact has no UID".into()))?;
    let mut url = url::Url::parse(&url).map_err(|e| CoreError::CardDav(e.to_string()))?;
    url.path_segments_mut()
        .map_err(|_| CoreError::CardDav("Invalid address book URL".into()))?
        .pop_if_empty()
        .push(&format!("{}.vcf", uid.trim_start_matches("urn:uuid:")));
    let href = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    conn.execute(
        "INSERT INTO carddav_objects(addressbook_id,entry_id,href,remote_exists,dirty,revision)
         VALUES (?1,?2,?3,0,1,1)",
        params![book, entry_id, href],
    )?;
    bump_entry_revision(conn, Some(entry_id))?;
    Ok(true)
}

/// As `attach_new_contact`, for a contact made here and not read from a file.
/// Over CardDAV a name without parts goes up as the given name too, for
/// clients that show the parts alone.
pub fn attach_contact_made_here(conn: &Connection, account_id: i64, entry_id: i64) -> Result<bool> {
    let outlook =
        get_config(conn, account_id)?.is_some_and(|config| config.kind == CardDavKind::Microsoft);
    if !outlook && new_contact_book(conn, account_id)?.is_some() {
        let document: String = conn.query_row(
            "SELECT document FROM contact_entries WHERE id=?1",
            [entry_id],
            |r| r.get(0),
        )?;
        if let Some(named) = vcard::name_as_given(&document)? {
            contact_entries::store(conn, Some(entry_id), &Card::parse(named)?)?;
        }
    }
    attach_new_contact(conn, account_id, entry_id)
}

/// The server's version of a contact that has no change waiting to upload.
pub(super) fn server_version(conn: &Connection, entry: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT e.document FROM carddav_objects o JOIN contact_entries e ON e.id=o.entry_id
             WHERE o.entry_id=?1 AND o.dirty=0 AND o.deleted=0 AND o.remote_exists=1",
            [entry],
            |r| r.get(0),
        )
        .optional()?)
}

/// Keep `server`, the version this contact had before an edit, beside the
/// edit for the user to choose. Returns false when it isn't in an address
/// book here.
pub(super) fn keep_server_version(conn: &Connection, entry: i64, server: &str) -> Result<bool> {
    let kept = conn.execute(
        "UPDATE carddav_objects SET conflict_vcard=?2,conflict_etag=etag,conflict_deleted=0,
           dirty=1
         WHERE entry_id=?1 AND deleted=0",
        params![entry, server],
    )? > 0;
    if kept {
        bump_entry_revision(conn, Some(entry))?;
    }
    Ok(kept)
}

/// Keep one complete version of a conflicting contact. Keeping the local
/// version uploads it over the server's current version on the next sync.
pub fn resolve_conflict(
    conn: &Connection,
    entry: i64,
    revision: i64,
    keep_local: bool,
) -> Result<()> {
    let actual: i64 = conn.query_row(
        "SELECT revision FROM contact_entries WHERE id=?1",
        [entry],
        |r| r.get(0),
    )?;
    if actual != revision {
        return Err(CoreError::Other(
            "Contact changed; reopen the conflict".into(),
        ));
    }
    let (id, book, href, server, etag, server_deleted, writable): (
        i64,
        i64,
        String,
        Option<String>,
        Option<String>,
        bool,
        bool,
    ) = conn.query_row(
        "SELECT o.id,o.addressbook_id,o.href,o.conflict_vcard,o.conflict_etag,o.conflict_deleted,
                b.read_only=0 AND b.available=1
         FROM carddav_objects o JOIN carddav_addressbooks b ON b.id=o.addressbook_id
         WHERE o.entry_id=?1",
        [entry],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        },
    )?;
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
        if etag.is_none() && !server_deleted {
            return Err(CoreError::Other(
                "Sync again before keeping your version".into(),
            ));
        }
        conn.execute(
            "UPDATE carddav_objects SET etag=conflict_etag,remote_exists=1-conflict_deleted,
               conflict_vcard=NULL,conflict_etag=NULL,conflict_deleted=0,dirty=1,
               revision=revision+1,last_error=NULL,graph_refused=NULL,graph_name_changes=?2
             WHERE id=?1",
            params![id, ContactName::ALL_CHANGES],
        )?;
        return bump_entry_revision(conn, Some(entry));
    }
    let Some(card) = server else {
        return forget_object(conn, id);
    };
    conn.execute(
        "UPDATE carddav_objects SET dirty=0,deleted=0,conflict_vcard=NULL,conflict_etag=NULL,
           conflict_deleted=0,last_error=NULL,graph_refused=NULL
         WHERE id=?1",
        [id],
    )?;
    apply_remote(conn, book, &href, etag.as_deref(), &Card::parse(card)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    fn google_config() -> CardDavConfig {
        CardDavConfig {
            account_id: 1,
            kind: CardDavKind::Google,
            base_url: "https://www.googleapis.com/.well-known/carddav".into(),
            username: "me@test.dev".into(),
            principal_url: Some(
                "https://www.googleapis.com/carddav/v1/principals/me@test.dev/".into(),
            ),
            home_set_url: "https://www.googleapis.com/carddav/v1/principals/me@test.dev/lists/"
                .into(),
            enabled: true,
            last_error: None,
        }
    }

    #[test]
    fn connections_saved_before_google_contacts_sign_in_with_a_password() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO carddav_config (account_id,base_url,username,home_set_url)
             VALUES (1,'https://dav.test/','me','https://dav.test/books/')",
            [],
        )
        .unwrap();
        assert_eq!(
            get_config(&conn, 1).unwrap().unwrap().kind,
            CardDavKind::Generic
        );
        assert_eq!(
            list_connections(&conn).unwrap()[0].kind,
            CardDavKind::Generic
        );
    }

    #[test]
    fn a_google_contacts_connection_keeps_its_kind() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        upsert_config(&conn, &google_config()).unwrap();
        assert_eq!(get_config(&conn, 1).unwrap(), Some(google_config()));
        assert_eq!(enabled_configs(&conn).unwrap(), [google_config()]);
        assert_eq!(
            list_connections(&conn).unwrap()[0].kind,
            CardDavKind::Google
        );

        // Connecting a CardDAV server instead replaces the connection.
        let server = CardDavConfig {
            kind: CardDavKind::Generic,
            base_url: "https://dav.test/".into(),
            ..google_config()
        };
        upsert_config(&conn, &server).unwrap();
        assert_eq!(get_config(&conn, 1).unwrap(), Some(server));
        assert!(
            conn.execute("UPDATE carddav_config SET kind='icloud'", [])
                .is_err()
        );
    }
}
