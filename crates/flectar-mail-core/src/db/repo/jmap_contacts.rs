//! Contacts of JMAP accounts (RFC 9610) as this device keeps them: where
//! each account keeps them on its server, its address books, and its cards
//! with the entries that show them (see migration 95). Those entries are
//! read-only until edits upload.

use super::contact_entries;
use crate::carddav::vcard::{self, Card};
use crate::error::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

/// Where an account's contacts are on its server, and how far their sync
/// got: the states of its address books and of its cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactAccount {
    pub remote_account_id: String,
    pub book_state: Option<String>,
    pub card_state: Option<String>,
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
            "SELECT remote_account_id, book_state, card_state FROM jmap_contact_accounts
             WHERE account_id = ?1",
            [account_id],
            |row| {
                Ok(ContactAccount {
                    remote_account_id: row.get(0)?,
                    book_state: row.get(1)?,
                    card_state: row.get(2)?,
                })
            },
        )
        .optional()?)
}

/// Starts keeping the contacts the server keeps for the account in
/// `remote_account_id`, or goes on keeping them. The cards of another
/// remote account are other cards, so a new one starts over without them.
pub fn open(conn: &Connection, account_id: i64, remote_account_id: &str) -> Result<ContactAccount> {
    match account(conn, account_id)? {
        Some(current) if current.remote_account_id == remote_account_id => {
            conn.execute(
                "UPDATE jmap_contact_accounts SET available = 1 WHERE account_id = ?1",
                [account_id],
            )?;
            Ok(current)
        }
        current => {
            if current.is_some() {
                forget(conn, account_id)?;
            }
            conn.execute(
                "INSERT INTO jmap_contact_accounts (account_id, remote_account_id) VALUES (?1, ?2)",
                params![account_id, remote_account_id],
            )?;
            Ok(ContactAccount {
                remote_account_id: remote_account_id.to_owned(),
                book_state: None,
                card_state: None,
            })
        }
    }
}

/// Forgets an account's JMAP contacts with the entries that showed them, as
/// when another way of syncing them takes over. Returns whether it had any.
pub fn forget(conn: &Connection, account_id: i64) -> Result<bool> {
    conn.execute(
        "DELETE FROM contact_entries
         WHERE id IN (SELECT entry_id FROM jmap_cards WHERE account_id = ?1)",
        [account_id],
    )?;
    Ok(conn.execute(
        "DELETE FROM jmap_contact_accounts WHERE account_id = ?1",
        [account_id],
    )? > 0)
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
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BooksPut {
    /// Whether an address book is new or reads differently.
    pub changed: bool,
    /// Whether the user subscribed to one that was left out, whose cards no
    /// change of cards reports.
    pub widened: bool,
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
        put.widened |= book.is_subscribed && stored.is_some_and(|stored| !stored.is_subscribed);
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
/// more, with their entries. Returns whether there were any.
pub fn remove_unsubscribed(conn: &Connection, account_id: i64) -> Result<bool> {
    let cards = conn
        .prepare(
            "SELECT remote_id FROM jmap_cards c WHERE account_id = ?1 AND NOT EXISTS (
               SELECT 1 FROM jmap_card_books l JOIN jmap_address_books b ON b.id = l.book_id
               WHERE l.card_id = c.id AND b.is_subscribed = 1)",
        )?
        .query_map([account_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for card in &cards {
        remove_card(conn, account_id, card)?;
    }
    Ok(!cards.is_empty())
}

/// The account's cards on this device, by remote id.
pub fn card_ids(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare("SELECT remote_id FROM jmap_cards WHERE account_id = ?1")?
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Shows a card the server sent: `card` is its JSON, kept as is, and
/// `converted` the card as a vCard, or why it couldn't be converted, in
/// which case an entry it had keeps its last good version. The card goes
/// into the entry that showed it, or else into a contact kept on this
/// device from this account (see [`note_kept_contacts`]) with its UID and
/// the same document, or else into a new entry. A kept contact changed
/// while the account was gone stays apart, as nothing would tell its
/// changes from the server's. Returns whether an entry changed.
pub fn put_card(
    conn: &Connection,
    account_id: i64,
    remote_id: &str,
    card: &str,
    books: &[String],
    converted: std::result::Result<&Card, &str>,
) -> Result<bool> {
    let existing = conn
        .query_row(
            "SELECT c.entry_id, e.document FROM jmap_cards c
             LEFT JOIN contact_entries e ON e.id = c.entry_id
             WHERE c.account_id = ?1 AND c.remote_id = ?2",
            params![account_id, remote_id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?;
    let (entry, changed, error) = match converted {
        Err(error) => (existing.and_then(|(entry, _)| entry), false, Some(error)),
        Ok(converted) => {
            let target = match existing {
                Some((Some(entry), document)) => Some((entry, document)),
                _ => kept(conn, account_id, converted)?.map(|entry| (entry, None)),
            };
            let (entry, changed) = match target {
                Some((entry, Some(document)))
                    if vcard::equivalent(&document, converted.document()) =>
                {
                    (entry, false)
                }
                Some((entry, Some(_))) => {
                    (contact_entries::store(conn, Some(entry), converted)?, true)
                }
                // A kept contact holds the card already.
                Some((entry, None)) => (entry, true),
                None => (contact_entries::store(conn, None, converted)?, true),
            };
            conn.execute(
                "UPDATE contact_entries SET detached_unsynced = 0, detached_from = NULL
                 WHERE id = ?1",
                [entry],
            )?;
            (Some(entry), changed, None)
        }
    };
    let card_id: i64 = conn.query_row(
        "INSERT INTO jmap_cards (account_id, remote_id, entry_id, card, last_error)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (account_id, remote_id) DO UPDATE SET entry_id = excluded.entry_id,
           card = excluded.card, last_error = excluded.last_error
         RETURNING id",
        params![account_id, remote_id, entry, card, error],
        |row| row.get(0),
    )?;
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

/// A contact kept on this device from the account (see
/// [`note_kept_contacts`]) that has the card's UID and document and shows
/// no other card.
fn kept(conn: &Connection, account_id: i64, card: &Card) -> Result<Option<i64>> {
    let Some(uid) = vcard::uid(card.document()) else {
        return Ok(None);
    };
    let found = conn
        .query_row(
            "SELECT id, document FROM contact_entries e WHERE uid = ?1
               AND detached_from = (SELECT email FROM accounts WHERE id = ?2) COLLATE NOCASE
               AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
               AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
             ORDER BY id LIMIT 1",
            params![uid, account_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    Ok(found
        .filter(|(_, document)| vcard::equivalent(document, card.document()))
        .map(|(id, _)| id))
}

/// Removes a card the server no longer has, or that no address book the
/// user subscribed to holds, with its entry. Returns whether it had one.
pub fn remove_card(conn: &Connection, account_id: i64, remote_id: &str) -> Result<bool> {
    let Some((card_id, entry)) = conn
        .query_row(
            "SELECT id, entry_id FROM jmap_cards WHERE account_id = ?1 AND remote_id = ?2",
            params![account_id, remote_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()?
    else {
        return Ok(false);
    };
    if let Some(entry) = entry {
        conn.execute("DELETE FROM contact_entries WHERE id = ?1", [entry])?;
    }
    conn.execute("DELETE FROM jmap_cards WHERE id = ?1", [card_id])?;
    Ok(entry.is_some())
}

/// Keeps the contacts of the account's cards on this device as local
/// contacts, as removing the account does, when the account moves to
/// another JMAP server or account, whose cards are other cards. One of
/// those with a kept contact's UID and document links it again.
pub fn keep_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    note_kept_contacts(conn, account_id)?;
    conn.execute(
        "DELETE FROM jmap_contact_accounts WHERE account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// Notes on the contacts of an account's JMAP cards, which stay on this
/// device when the account goes, the account they were kept from, as
/// `repo::carddav::note_kept_contacts` does for CardDAV cards.
pub(super) fn note_kept_contacts(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE contact_entries SET detached_from = (SELECT email FROM accounts WHERE id = ?1)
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
    fn cards_show_as_read_only_entries_of_their_account() {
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
        assert!(record.details.read_only);
        assert_eq!(record.details.sync, ContactSync::Synced);
        let accounts = conn
            .prepare("SELECT account_id FROM directory_accounts WHERE contact_id = ?1")
            .unwrap()
            .query_map([id], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(accounts, [1]);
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

    #[test]
    fn a_contact_kept_from_a_removed_account_shows_its_card_again() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let (ada, bob) = (card("ada", "Ada"), card("bob", "Bob"));
        put_card(&conn, 1, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        put_card(&conn, 1, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        let (kept_ada, kept_bob) = (
            entry(&conn, 1, "c1").unwrap(),
            entry(&conn, 1, "c2").unwrap(),
        );
        accounts::delete(&conn, 1).unwrap();
        let record = contacts::get_record(&conn, kept_ada).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Local);
        // Changed on this device while the account was gone.
        contact_entries::store(&conn, Some(kept_bob), &card("bob", "Robert")).unwrap();
        // The account comes back under another id.
        add_account(&conn, 3, "me@test.dev");
        open(&conn, 3, "remote").unwrap();
        put_books(&conn, 3, &[book("personal", "Personal", true)]).unwrap();
        put_card(&conn, 3, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        put_card(&conn, 3, "c2", "{}", &books(&["personal"]), Ok(&bob)).unwrap();
        assert_eq!(entry(&conn, 3, "c1"), Some(kept_ada));
        assert_ne!(entry(&conn, 3, "c2"), Some(kept_bob));
        let record = contacts::get_record(&conn, kept_bob).unwrap().unwrap();
        assert_eq!(
            (record.name.as_str(), record.details.sync),
            ("Robert", ContactSync::Local)
        );
    }

    #[test]
    fn contacts_stay_on_this_device_when_the_account_moves_server() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let jmap = |url| accounts::NewAccount {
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
        accounts::update_password(&conn, 1, &jmap("https://old.test.dev")).unwrap();
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        let ada = card("ada", "Ada");
        put_card(&conn, 1, "c1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        let kept = entry(&conn, 1, "c1").unwrap();
        // The new server's cards are other cards, so its sync starts over.
        accounts::update_password(&conn, 1, &jmap("https://new.test.dev")).unwrap();
        assert_eq!(account(&conn, 1).unwrap(), None);
        let record = contacts::get_record(&conn, kept).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Local);
        // The same card there links the contact again.
        open(&conn, 1, "remote").unwrap();
        put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap();
        put_card(&conn, 1, "n1", "{}", &books(&["personal"]), Ok(&ada)).unwrap();
        assert_eq!(entry(&conn, 1, "n1"), Some(kept));
    }

    #[test]
    fn cards_follow_the_address_books_the_user_subscribed_to() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        open(&conn, 1, "remote").unwrap();
        let new = BooksPut {
            changed: true,
            widened: false,
        };
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap(),
            new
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
            new
        );
        relink_cards(&conn, 1).unwrap();
        assert_eq!(links(&conn), 2);
        assert!(!remove_unsubscribed(&conn, 1).unwrap());
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", false)]).unwrap(),
            new
        );
        assert!(remove_unsubscribed(&conn, 1).unwrap());
        assert_eq!(entry(&conn, 1, "c1"), None);
        assert!(card_ids(&conn, 1).unwrap().is_empty());
        // Subscribing again shows cards no change reports.
        assert_eq!(
            put_books(&conn, 1, &[book("personal", "Personal", true)]).unwrap(),
            BooksPut {
                changed: true,
                widened: true
            }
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
        assert!(forget(&conn, 1).unwrap());
        assert!(!forget(&conn, 1).unwrap());
        assert_eq!(account(&conn, 1).unwrap(), None);
    }
}
