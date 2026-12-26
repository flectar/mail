//! Microsoft contacts use the same local address books and conflict model
//! as CardDAV. Folder and contact deltas commit together, including moves.
use super::{accounts, carddav, contact_entries};
use crate::carddav::vcard::{self, Card};
use crate::error::{CoreError, Result};
use crate::models::{AddressBook, CardDavKind, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) const DEFAULT_BOOK: &str = "https://graph.microsoft.com/v1.0/me/contacts";
pub(crate) const DEFAULT_NAME: &str = "Outlook Contacts";

/// Check both the provider and the owner. /me on a shared mailbox would
/// silently expose the signing user's personal contacts.
pub(crate) fn owner(conn: &Connection, account: i64) -> Result<String> {
    let a = accounts::get_config(conn, account)?
        .ok_or_else(|| CoreError::NotFound("Microsoft account".into()))?;
    if !a.can_sync_outlook_contacts() {
        return Err(CoreError::Other(
            "Sign in with a Microsoft account to connect its own Outlook contacts".into(),
        ));
    }
    if carddav::get_config(conn, account)?.is_some_and(|c| c.kind != CardDavKind::Microsoft) {
        return Err(CoreError::Other(
            "Disconnect CardDAV before connecting Outlook contacts".into(),
        ));
    }
    Ok(a.email)
}

pub(crate) fn connect(conn: &Connection, account: i64, email: String) -> Result<Vec<AddressBook>> {
    if owner(conn, account)? != email {
        return Err(changed());
    }
    let cfg = carddav::CardDavConfig {
        account_id: account,
        kind: CardDavKind::Microsoft,
        base_url: DEFAULT_BOOK.into(),
        username: email,
        principal_url: None,
        home_set_url: DEFAULT_BOOK.into(),
        enabled: true,
        last_error: None,
    };
    carddav::upsert_config(conn, &cfg)?;
    conn.execute(
        "UPDATE carddav_config SET graph_generation=?2 WHERE account_id=?1",
        params![account, vcard::new_uid()],
    )?;
    let id = carddav::upsert_addressbook(conn, account, DEFAULT_BOOK, Some(DEFAULT_NAME), false)?;
    carddav::ensure_default(conn, account, id)?;
    carddav::list_addressbooks(conn, Some(account))
}

fn changed() -> CoreError {
    CoreError::Other("Outlook contacts connection changed during sync".into())
}

#[derive(Clone)]
pub(crate) struct Session {
    pub account: i64,
    pub email: String,
    generation: String,
}

pub(crate) struct State {
    pub session: Session,
    pub folder_delta: Option<String>,
    pub folders: BTreeMap<Option<String>, Book>,
    pub outstanding: Vec<Creation>,
}

pub(crate) struct Book {
    pub name: String,
    pub cursor: Option<String>,
}

pub(crate) struct Creation {
    pub object: i64,
    pub revision: i64,
    pub marker: String,
    pub folder: Option<String>,
}

pub(crate) fn state(conn: &Connection, account: i64) -> Result<State> {
    let email = owner(conn, account)?;
    let (generation, folder_delta) = conn
        .query_row(
            "SELECT graph_generation,graph_folder_delta FROM carddav_config
         WHERE account_id=?1 AND kind='microsoft' AND enabled=1 AND username=?2",
            params![account, email],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(changed)?;
    let folders = conn
        .prepare(
            "SELECT graph_folder_id,display_name,sync_token FROM carddav_addressbooks
        WHERE account_id=?1 AND available=1 AND enabled=1",
        )?
        .query_map([account], |r| {
            Ok((
                r.get(0)?,
                Book {
                    name: r.get(1)?,
                    cursor: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let outstanding = conn
        .prepare(
            "SELECT o.id,o.graph_create_revision,o.graph_create_id,b.graph_folder_id
        FROM carddav_objects o JOIN carddav_addressbooks b ON b.id=o.addressbook_id
        WHERE b.account_id=?1 AND o.graph_create_id IS NOT NULL",
        )?
        .query_map([account], |r| {
            Ok(Creation {
                object: r.get(0)?,
                revision: r.get(1)?,
                marker: r.get(2)?,
                folder: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(State {
        session: Session {
            account,
            email,
            generation,
        },
        folder_delta,
        folders,
        outstanding,
    })
}

impl Session {
    pub fn check(&self, conn: &Connection) -> Result<()> {
        let current = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM carddav_config c JOIN accounts a ON c.account_id=a.id
             WHERE c.account_id=?1 AND c.graph_generation=?2 AND c.enabled=1
             AND c.kind='microsoft' AND a.email=?3)",
            params![self.account, self.generation, self.email],
            |r| r.get::<_, bool>(0),
        )?;
        if !current {
            return Err(changed());
        }
        Ok(())
    }
}

pub(crate) struct Pull {
    pub folder: Option<String>,
    pub url: String,
    pub name: String,
    pub cursor: String,
    pub full: bool,
    pub changes: BTreeMap<String, Option<Remote>>,
}

pub(crate) struct Remote {
    pub tag: String,
    pub card: Card,
}

pub(crate) struct Upload {
    pub folder: Option<String>,
    pub change: carddav::PendingUpload,
}

/// All arrivals precede removals. A contact moved from A to B retains its
/// entry, local changes and favorites whichever folder was enumerated first.
pub(crate) fn apply(
    conn: &Connection,
    session: &Session,
    folder_delta: &str,
    pulls: Vec<Pull>,
) -> Result<(bool, Vec<Upload>)> {
    let account = session.account;
    let mut changed_books = false;
    let old = carddav::list_addressbooks(conn, Some(account))?;
    let mut urls = HashSet::new();
    let mut folders = HashMap::new();
    let mut removals = Vec::new();
    let mut updated = false;
    for pull in pulls {
        let book = carddav::upsert_addressbook(conn, account, &pull.url, Some(&pull.name), false)?;
        if !old
            .iter()
            .any(|b| b.id == book && b.enabled && b.display_name.as_ref() == Some(&pull.name))
        {
            changed_books = true;
        }
        conn.execute(
            "UPDATE carddav_addressbooks SET graph_folder_id=?2 WHERE id=?1",
            params![book, pull.folder],
        )?;
        urls.insert(pull.url);
        folders.insert(book, pull.folder);
        if pull.full {
            for (id, _) in carddav::object_etags(conn, book)? {
                if !pull.changes.contains_key(&id) {
                    removals.push((book, id));
                }
            }
        }
        for (id, remote) in pull.changes {
            if let Some(remote) = remote {
                updated |= receive(conn, account, book, &id, &remote)?;
            } else {
                removals.push((book, id));
            }
        }
        carddav::set_sync_state(conn, book, None, Some(&pull.cursor), now_ms())?;
    }
    for (book, id) in removals {
        carddav::remove_remote(conn, book, &id)?;
        updated = true;
    }
    if changed_books || old.iter().any(|b| b.enabled && !urls.contains(&b.url)) {
        carddav::retain_addressbooks(conn, account, &urls, &[])?;
        updated = true;
    }
    conn.execute(
        "UPDATE carddav_config SET graph_folder_delta=?2 WHERE account_id=?1",
        params![account, folder_delta],
    )?;
    let uploads = carddav::pending_uploads(conn, account)?
        .into_iter()
        .map(|change| {
            let folder = folders
                .get(&change.addressbook_id)
                .ok_or_else(changed)?
                .clone();
            Ok(Upload { folder, change })
        })
        .collect::<Result<_>>()?;
    Ok((updated, uploads))
}

pub(crate) fn receive(
    conn: &Connection,
    account: i64,
    book: i64,
    id: &str,
    remote: &Remote,
) -> Result<bool> {
    let moved = conn.execute(
        "UPDATE carddav_objects SET addressbook_id=?1
        WHERE href=?2 AND addressbook_id<>?1 AND addressbook_id IN
        (SELECT id FROM carddav_addressbooks WHERE account_id=?3)",
        params![book, id, account],
    )?;
    let existing = conn
        .query_row(
            "SELECT o.etag,e.document FROM carddav_objects o
        JOIN contact_entries e ON e.id=o.entry_id WHERE o.addressbook_id=?1 AND o.href=?2",
            params![book, id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((tag, _)) = &existing
        && tag.as_deref() == Some(&remote.tag)
    {
        return Ok(moved > 0);
    }
    // A reconnected copy can have a different vCard property order or
    // extra local-only fields even when all Outlook fields match.
    let previous = match existing {
        Some((_, doc)) => Some(doc),
        None => match vcard::uid(remote.card.document()) {
            Some(uid) => carddav::kept_contact(conn, book, &uid)?.map(|(_, doc)| doc),
            None => None,
        },
    };
    let overlay;
    let card = if let Some(doc) = previous {
        overlay = crate::graph::contacts::mapping::overlay(&doc, &remote.card)?;
        &overlay
    } else {
        &remote.card
    };
    carddav::apply_remote(conn, book, id, Some(&remote.tag), card)?;
    Ok(true)
}

pub(crate) fn begin_create(
    conn: &Connection,
    session: &Session,
    create: &Creation,
) -> Result<bool> {
    session.check(conn)?;
    Ok(conn.execute(
        "UPDATE carddav_objects SET graph_create_id=?2,graph_create_revision=?3
          WHERE id=?1 AND revision=?3 AND dirty=1 AND deleted=0 AND remote_exists=0
          AND graph_create_id IS NULL AND conflict_deleted=0 AND conflict_vcard IS NULL",
        params![create.object, create.marker, create.revision],
    )? == 1)
}

pub(crate) fn rejected(
    conn: &Connection,
    object: i64,
    revision: i64,
    reason: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE carddav_objects SET graph_create_id=NULL,graph_create_revision=NULL,
         deleted=CASE WHEN revision=?2 AND ?3 IS NOT NULL THEN 0 ELSE deleted END,
         graph_refused=CASE WHEN revision=?2 THEN ?3 END WHERE id=?1",
        params![object, revision, reason],
    )?;
    Ok(())
}

pub(crate) fn uncertain(conn: &Connection, object: i64) -> Result<()> {
    conn.execute(
        "UPDATE carddav_objects SET graph_refused=?2
         WHERE id=?1 AND graph_create_id IS NOT NULL",
        params![
            object,
            "Outlook has not confirmed this contact. Check Outlook before making another copy."
        ],
    )?;
    Ok(())
}

pub(crate) fn saved(
    conn: &Connection,
    object: i64,
    revision: i64,
    id: &str,
    remote: &Remote,
) -> Result<()> {
    let Some((entry, document, current)) = conn
        .query_row(
            "SELECT e.id,e.document,o.revision FROM carddav_objects o
         JOIN contact_entries e ON e.id=o.entry_id WHERE o.id=?1",
            [object],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(());
    };
    let merged = crate::graph::contacts::mapping::overlay(&document, &remote.card)?;
    if current != revision && vcard::uid(&document) != vcard::uid(merged.document()) {
        // A later edit owns the contents, but the new server id is permanent.
        let uid = vcard::uid(merged.document()).ok_or_else(changed)?;
        contact_entries::store(
            conn,
            Some(entry),
            &Card::parse(crate::graph::contacts::mapping::with_uid(&document, &uid))?,
        )?;
    }
    carddav::move_object(conn, object, id)?;
    rejected(conn, object, revision, None)?;
    carddav::acknowledge_upload(conn, object, revision, Some(&remote.tag), merged.document())
}
