//! Saved contacts. Each entry's vCard document is authoritative; its columns
//! and contact_values are a projection rewritten whenever the document is.
//! A synced entry is one that a CardDAV object or a JMAP card refers to (see
//! repo::carddav and repo::jmap_contacts).

use crate::{
    carddav::vcard::{self, Card},
    contact_name,
    error::{CoreError, Result},
    models::{ContactRecord, ContactSync, ContactValue, NewContactsFor},
    search::fold,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};

/// Insert or rewrite an entry from a card and return its id. Every write
/// advances the entry's revision.
pub fn store(conn: &Connection, id: Option<i64>, card: &Card) -> Result<i64> {
    let (document, record) = (card.document(), card.record());
    let photo = vcard::photo(document);
    let photo_hash = photo.as_deref().map(vcard::photo_hash);
    let values = record
        .details
        .emails
        .iter()
        .chain(&record.details.phones)
        .map(|value| value.value.as_str());
    let searchable = [
        record.name.as_str(),
        &record.company,
        &record.job_title,
        &record.website,
        &record.postal_address,
        &record.tags,
    ]
    .into_iter()
    .chain(values)
    .collect::<Vec<_>>()
    .join(" ");
    let folded = fold(&searchable);
    let columns = params![
        document,
        record.name,
        record.email,
        record.phone,
        record.company,
        record.job_title,
        record.website,
        record.birthday,
        record.postal_address,
        record.notes,
        record.tags,
        folded,
        photo_hash,
        vcard::uid(document),
    ];
    let id = match id {
        Some(id) => {
            conn.execute(
                "UPDATE contact_entries SET document = ?1, name = ?2, email = ?3, phone = ?4,
                   company = ?5, job_title = ?6, website = ?7, birthday = ?8,
                   postal_address = ?9, notes = ?10, tags = ?11, folded = ?12,
                   photo_hash = ?13, uid = ?14, revision = revision + 1
                 WHERE id = ?15",
                params_from_iter(columns.iter().copied().chain([&id as &dyn rusqlite::ToSql])),
            )?;
            conn.execute("DELETE FROM contact_values WHERE contact_id = ?1", [id])?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO contact_entries (document, name, email, phone, company, job_title,
                   website, birthday, postal_address, notes, tags, folded, photo_hash, uid)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                columns,
            )?;
            conn.last_insert_rowid()
        }
    };
    let mut insert = conn.prepare_cached(
        "INSERT INTO contact_values (contact_id, line, kind, value, label, preference)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (kind, values) in [
        ("EMAIL", &record.details.emails),
        ("TEL", &record.details.phones),
    ] {
        for value in values {
            let line = value
                .key
                .parse::<i64>()
                .map_err(|_| CoreError::Other("contact value has no document line".into()))?;
            insert.execute(params![
                id,
                line,
                kind,
                value.value,
                value.label,
                value.preference
            ])?;
        }
    }
    if let (Some(hash), Some(bytes)) = (photo_hash, photo) {
        conn.execute(
            "INSERT OR IGNORE INTO contact_photos (hash, bytes) VALUES (?1, ?2)",
            params![hash, bytes],
        )?;
    }
    Ok(id)
}

/// Fill the stored state, source, and values of saved records in two queries.
/// A suggestion's only value is its address, so saving it adds that address.
pub fn load_details(conn: &Connection, records: &mut [ContactRecord]) -> Result<()> {
    for record in records.iter_mut().filter(|record| record.id < 0) {
        record.details.emails = vec![ContactValue {
            value: record.email.clone(),
            preference: ContactValue::NO_PREFERENCE,
            ..Default::default()
        }];
    }
    let ids = records
        .iter()
        .map(|record| record.id)
        .filter(|id| *id > 0)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    struct State {
        revision: i64,
        photo_hash: Option<String>,
        source: Option<String>,
        shared_by: Option<i64>,
        shared_in: bool,
        read_only: bool,
        sync: ContactSync,
    }
    // A JMAP card is read-only when an address book holding it takes no
    // changes, but a contact made here that the server has no card of yet
    // is only on this device, and one that the server deleted goes up as new.
    // A change the server refused stays editable.
    let mut states = conn
        .prepare(&format!(
            "SELECT e.id, e.revision, e.photo_hash, e.detached_unsynced,
                    o.id IS NOT NULL OR j.id IS NOT NULL,
                    COALESCE(b.display_name, b.url,
                      (SELECT group_concat(jb.name, ', ' ORDER BY jb.sort_order,
                                           jb.name COLLATE NOCASE)
                       FROM jmap_card_books l JOIN jmap_address_books jb ON jb.id = l.book_id
                       WHERE l.card_id = j.id)),
                    COALESCE(ja.owner_name, a.email),
                    COALESCE(b.read_only, j.remote_id IS NOT NULL AND NOT {}),
                    COALESCE(b.available, ja.available, 1),
                    COALESCE(o.dirty, j.dirty, 0),
                    o.conflict_vcard IS NOT NULL OR COALESCE(o.conflict_deleted, 0)
                      OR j.conflict_card IS NOT NULL OR COALESCE(j.conflict_deleted, 0),
                    COALESCE(o.last_error, j.last_error), COALESCE(j.refused, o.graph_refused),
                    CASE WHEN ja.owner_name IS NOT NULL THEN ja.id END,
                    {}
             FROM contact_entries e
             LEFT JOIN carddav_objects o ON o.entry_id = e.id
             LEFT JOIN carddav_addressbooks b ON b.id = o.addressbook_id
             LEFT JOIN jmap_cards j ON j.entry_id = e.id
             LEFT JOIN jmap_contact_accounts ja ON ja.id = j.contact_account_id
             LEFT JOIN accounts a ON a.id = COALESCE(b.account_id, ja.account_id)
             WHERE e.id IN ({placeholders})",
            super::jmap_contacts::takes_this_version("j"),
            is_someone_elses("e.id")
        ))?
        .query_map(params_from_iter(&ids), |row| {
            let synced: bool = row.get(4)?;
            let available: bool = row.get(8)?;
            let error: Option<String> = row.get(11)?;
            let refused: Option<String> = row.get(12)?;
            let sync = if !synced {
                if row.get(3)? {
                    ContactSync::Detached
                } else {
                    ContactSync::Local
                }
            } else if row.get(10)? {
                ContactSync::Conflict
            } else if !available {
                ContactSync::Unavailable
            } else if let Some(error) = error.clone().or(refused) {
                ContactSync::Failed(error)
            } else if row.get(9)? {
                ContactSync::Pending
            } else {
                ContactSync::Synced
            };
            // A JMAP card's address books may not be known yet.
            let source = source(row.get(5)?, row.get(6)?);
            Ok((
                row.get::<_, i64>(0)?,
                State {
                    revision: row.get(1)?,
                    photo_hash: row.get(2)?,
                    source,
                    shared_by: row.get(13)?,
                    shared_in: row.get(14)?,
                    read_only: synced && (row.get(7)? || !available || error.is_some()),
                    sync,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut values = HashMap::<(i64, String), Vec<ContactValue>>::new();
    let mut statement = conn.prepare(&format!(
        "SELECT contact_id, kind, line, value, label, preference FROM contact_values
         WHERE contact_id IN ({placeholders}) ORDER BY contact_id, line"
    ))?;
    let rows = statement.query_map(params_from_iter(&ids), |row| {
        Ok((
            (row.get::<_, i64>(0)?, row.get::<_, String>(1)?),
            ContactValue {
                key: row.get::<_, i64>(2)?.to_string(),
                value: row.get(3)?,
                label: row.get(4)?,
                preference: row.get(5)?,
            },
        ))
    })?;
    for row in rows {
        let (key, value) = row?;
        values.entry(key).or_default().push(value);
    }
    for record in records.iter_mut().filter(|record| record.id > 0) {
        if let Some(state) = states.remove(&record.id) {
            record.details.revision = state.revision;
            record.details.photo_hash = state.photo_hash;
            record.details.source = state.source;
            record.details.shared_by = state.shared_by;
            record.details.shared_in = state.shared_in;
            record.details.read_only = state.read_only;
            record.details.sync = state.sync;
        }
        for (kind, target) in [
            ("EMAIL", &mut record.details.emails),
            ("TEL", &mut record.details.phones),
        ] {
            *target = values
                .remove(&(record.id, kind.to_owned()))
                .unwrap_or_default();
        }
    }
    Ok(())
}

/// Where a contact is: its address book, and the account that has that, or
/// whoever shares it.
fn source(book: Option<String>, whose: Option<String>) -> Option<String> {
    match (book, whose) {
        (Some(book), Some(whose)) => Some(format!("{book} · {whose}")),
        (book, whose) => book.or(whose),
    }
}

/// Whether an edit leaves every field stored in the vCard unchanged.
pub(super) fn same_fields(current: &ContactRecord, edited: &ContactRecord) -> bool {
    let values = |values: &[ContactValue]| {
        values
            .iter()
            .filter(|value| !value.value.trim().is_empty())
            .map(|value| {
                (
                    value.value.trim().to_owned(),
                    value.label.clone(),
                    value.preference,
                )
            })
            .collect::<Vec<_>>()
    };
    let fields = |record: &ContactRecord| {
        [
            record.name.trim().to_owned(),
            record.company.clone(),
            record.job_title.clone(),
            record.website.clone(),
            record.birthday.clone(),
            record.postal_address.clone(),
            record.notes.clone(),
            record.tags.clone(),
        ]
    };
    // Parts that weren't read are the ones the contact has.
    let same_parts = match (&current.details.name_parts, &edited.details.name_parts) {
        (Some(current), Some(edited)) => current.trimmed() == edited.trimmed(),
        _ => true,
    };
    same_parts
        && fields(current) == fields(edited)
        && values(&current.details.emails) == values(&edited.details.emails)
        && values(&current.details.phones) == values(&edited.details.phones)
}

fn validate(record: &ContactRecord) -> Result<()> {
    for value in record.details.emails.iter().chain(&record.details.phones) {
        if value.label.contains(['\r', '\n', ':', ';', '"', '\\'])
            || value.value.contains(['\r', '\n'])
        {
            return Err(CoreError::Other(
                "Contact email, phone, or label contains invalid characters".into(),
            ));
        }
    }
    if record.name.trim().is_empty() && record.email.is_empty() && record.phone.is_empty() {
        return Err(CoreError::Other(
            "Enter a name, email address, or phone number.".into(),
        ));
    }
    Ok(())
}

/// The address book that a new contact made for `new` goes to: whose it is,
/// and its name. As saving does, the one of whoever shares theirs comes
/// first, then CardDAV, then JMAP. None keeps it on this device.
pub fn destination(
    conn: &Connection,
    new: NewContactsFor,
) -> Result<Option<(NewContactsFor, String)>> {
    use super::jmap_contacts;
    if let Some(theirs) = new.shared_by
        && let Some((_, name)) = jmap_contacts::new_contact_book(conn, theirs)?
    {
        let owner = jmap_contacts::get(conn, theirs)?.and_then(|theirs| theirs.owner);
        let name = source(Some(name), owner.map(|owner| owner.name));
        return Ok(name.map(|name| (new, name)));
    }
    let own = NewContactsFor {
        shared_by: None,
        ..new
    };
    if let Some((_, url, name)) = super::carddav::new_contact_book(conn, own.account_id)? {
        return Ok(Some((own, name.unwrap_or(url))));
    }
    let Some(account) = jmap_contacts::of_account(conn, own.account_id)? else {
        return Ok(None);
    };
    let book = jmap_contacts::new_contact_book(conn, account.id)?;
    Ok(book.map(|(_, name)| (own, name)))
}

/// Queues the contact `id`, just saved from `record`, for upload to the
/// address book of the account it was made for, when that is a single one
/// (see [`destination`]). A suggestion from a shared mailbox's mail stays on
/// this device, as the address books there are someone else's.
pub fn attach_new(conn: &Connection, record: &ContactRecord, id: i64) -> Result<()> {
    let [account_id] = record.account_ids[..] else {
        return Ok(());
    };
    // One saved before has its id, and a suggestion a negative one.
    let suggested = record.id < 0;
    if record.id > 0 || (suggested && super::accounts::is_shared(conn, account_id)?) {
        return Ok(());
    }
    if let Some(theirs) = record.details.shared_by
        && super::jmap_contacts::attach_new_contact_to(conn, theirs, id)?
    {
        return Ok(());
    }
    if !super::carddav::attach_contact_made_here(conn, account_id, id)? {
        super::jmap_contacts::attach_new_contact(conn, account_id, id)?;
    }
    Ok(())
}

/// A contact to edit, with the parts of its name, which only its document
/// has.
pub fn open(conn: &Connection, id: i64) -> Result<Option<ContactRecord>> {
    let Some(mut record) = super::contacts::get_record(conn, id)? else {
        return Ok(None);
    };
    record.details.name_parts = Some(if id > 0 {
        let document: String = conn.query_row(
            "SELECT document FROM contact_entries WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        vcard::name_parts(&document)
    } else {
        Default::default()
    });
    Ok(Some(record))
}

/// An edit made in the contact as it is now (see [`rebase`]).
struct Rebased {
    record: ContactRecord,
    /// The same field was changed on both sides, and differently.
    clash: bool,
    /// This device's whole version: where the two sides changed the same
    /// address or number, the list is as edited, so one that another device
    /// added meanwhile isn't in it. Only the server's version has that one.
    mine: ContactRecord,
}

/// Whether a field was changed on both sides, and differently. `same` tells
/// a change from a value that is only written differently.
fn clashes(before: &str, mine: &str, theirs: &str, same: fn(&str, &str) -> bool) -> bool {
    !same(mine, before) && !same(theirs, before) && !same(mine, theirs)
}

fn same_text(a: &str, b: &str) -> bool {
    a.trim() == b.trim()
}

/// Whether two lists of types or tags have the same ones, in any order and
/// with any capitals.
fn same_set(a: &str, b: &str) -> bool {
    let set = |list: &str| {
        list.split(',')
            .map(|entry| entry.trim().to_lowercase())
            .filter(|entry| !entry.is_empty())
            .collect::<HashSet<_>>()
    };
    set(a) == set(b)
}

/// Save what changed between `opened` and `edited` in the contact as it is
/// now, and return its id, or `None` when it is gone. Where the server
/// changed the same field differently since it was opened, its version stays
/// beside the edit for the user to choose. A contact only on this device
/// takes the edit.
pub fn save_edit(
    conn: &Connection,
    opened: &ContactRecord,
    edited: &ContactRecord,
) -> Result<Option<i64>> {
    let Some(current) = open(conn, edited.id)? else {
        return Ok(None);
    };
    if current.details.revision == opened.details.revision {
        return save(conn, edited).map(Some);
    }
    let rebased = rebase(opened, edited, &current);
    if rebased.clash
        && let Some(server) = server_version(conn, current.id)?
        && rebase(opened, edited, Card::parse(server.as_str())?.record()).clash
    {
        let id = save(conn, &rebased.mine)?;
        if !super::carddav::keep_server_version(conn, id, &server)? {
            super::jmap_contacts::keep_server_version(conn, id, &server)?;
        }
        return Ok(Some(id));
    }
    save(conn, &rebased.record).map(Some)
}

fn server_version(conn: &Connection, id: i64) -> Result<Option<String>> {
    match super::carddav::server_version(conn, id)? {
        None => super::jmap_contacts::server_version(conn, id),
        version => Ok(version),
    }
}

/// What changed between `opened` and `edited`, made in the contact as it is
/// now. A sync may have rewritten it while it was open, and what the user
/// didn't touch stays as the sync left it.
fn rebase(opened: &ContactRecord, edited: &ContactRecord, current: &ContactRecord) -> Rebased {
    let mut clash = false;
    let mut rebased = current.clone();
    rebased.clear_stand_in_name();
    for (field, before, after) in [
        (&mut rebased.company, &opened.company, &edited.company),
        (&mut rebased.job_title, &opened.job_title, &edited.job_title),
        (&mut rebased.website, &opened.website, &edited.website),
        (&mut rebased.birthday, &opened.birthday, &edited.birthday),
        (
            &mut rebased.postal_address,
            &opened.postal_address,
            &edited.postal_address,
        ),
        (&mut rebased.notes, &opened.notes, &edited.notes),
    ] {
        clash |= clashes(before, after, field, same_text);
        if before.trim() != after.trim() {
            field.clone_from(after);
        }
    }
    clash |= clashes(&opened.tags, &edited.tags, &rebased.tags, same_set);
    if opened.tags.trim() != edited.tags.trim() {
        rebased.tags.clone_from(&edited.tags);
    }
    if opened.is_favorite != edited.is_favorite {
        rebased.is_favorite = edited.is_favorite;
    }
    clash |= rebase_name(opened, edited, &mut rebased);
    let (before, after) = (&opened.details, &edited.details);
    let now = &current.details;
    let details = &mut rebased.details;
    let emails = rebase_values(&before.emails, &after.emails, &mut details.emails, address);
    let phones = rebase_values(&before.phones, &after.phones, &mut details.phones, number);
    rebased.refresh_primary_values();
    let mut mine = rebased.clone();
    if emails {
        mine.details.emails = as_edited(&after.emails, &now.emails, address);
    }
    if phones {
        mine.details.phones = as_edited(&after.phones, &now.phones, number);
    }
    mine.refresh_primary_values();
    Rebased {
        record: rebased,
        clash: clash || emails || phones,
        mine,
    }
}

/// Returns whether both sides changed the same part, and differently.
fn rebase_name(
    opened: &ContactRecord,
    edited: &ContactRecord,
    rebased: &mut ContactRecord,
) -> bool {
    let mut clash = false;
    let parts = |record: &ContactRecord| record.details.name_parts.clone().unwrap_or_default();
    let (before, after, current) = (parts(opened), parts(edited), parts(rebased));
    let mut merged = current.clone();
    for (part, before, after) in [
        (&mut merged.prefix, &before.prefix, &after.prefix),
        (&mut merged.given, &before.given, &after.given),
        (&mut merged.middle, &before.middle, &after.middle),
        (&mut merged.surname, &before.surname, &after.surname),
        (
            &mut merged.second_surname,
            &before.second_surname,
            &after.second_surname,
        ),
        (&mut merged.suffix, &before.suffix, &after.suffix),
    ] {
        clash |= clashes(before, after, part, same_text);
        if before.trim() != after.trim() {
            part.clone_from(after);
        }
    }
    // A full name that followed its parts follows them again, and one that
    // was typed stays as typed.
    let followed = contact_name::follow(&opened.name, &before, &after);
    if edited.name.trim() == followed.trim() {
        rebased.name = contact_name::follow(&rebased.name, &current, &merged);
    } else if edited.name.trim() != opened.name.trim() {
        clash |= clashes(&opened.name, &edited.name, &rebased.name, same_text);
        rebased.name.clone_from(&edited.name);
    }
    if rebased.details.name_parts.is_some() {
        rebased.details.name_parts = Some(merged);
    }
    clash
}

/// What an email address says, however it is written.
fn address(value: &str) -> String {
    value.trim().to_lowercase()
}

/// What a phone number says, without what only sets its digits apart (the
/// visual separators of RFC 3966 section 5.1.1, and what else is used so).
fn number(value: &str) -> String {
    value
        .chars()
        .filter(|ch| {
            !ch.is_whitespace()
                && !matches!(
                    ch,
                    '.' | '-' | '\u{2010}' | '\u{2011}' | '/' | '(' | ')' | '[' | ']'
                )
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Where `values` has the one that says the same as `wanted`: of several,
/// the one that is also written like it and has its types.
fn place_of(
    values: &[ContactValue],
    wanted: &ContactValue,
    says: fn(&str) -> String,
) -> Option<usize> {
    let said = says(&wanted.value);
    values
        .iter()
        .enumerate()
        .filter(|(_, value)| says(&value.value) == said)
        .min_by_key(|(_, value)| {
            (
                !same_text(&value.value, &wanted.value),
                !same_set(&value.label, &wanted.label),
            )
        })
        .map(|(place, _)| place)
}

/// The edited list, with the places its values have in the document now.
fn as_edited(
    edited: &[ContactValue],
    current: &[ContactValue],
    says: fn(&str) -> String,
) -> Vec<ContactValue> {
    let mut left = current.to_vec();
    edited
        .iter()
        .map(|value| ContactValue {
            key: place_of(&left, value, says)
                .map(|place| left.remove(place).key)
                .unwrap_or_default(),
            ..value.clone()
        })
        .collect()
}

/// The value that is preferred over all others, when one is.
fn preferred(values: &[ContactValue], says: fn(&str) -> String) -> Option<String> {
    values
        .iter()
        .filter(|value| value.preference < ContactValue::NO_PREFERENCE)
        .min_by_key(|value| value.preference)
        .map(|value| says(&value.value))
}

/// Addresses and numbers are told apart by what they say, as their keys are
/// places in the document that a sync moves. Returns whether both sides
/// changed the same one, and differently.
fn rebase_values(
    opened: &[ContactValue],
    edited: &[ContactValue],
    current: &mut Vec<ContactValue>,
    says: fn(&str) -> String,
) -> bool {
    if opened == edited {
        return false;
    }
    // Returns whether both sides changed its types, and differently.
    let edit = |value: &mut ContactValue, before: &ContactValue, after: &ContactValue| {
        let clash = clashes(&before.label, &after.label, &value.label, same_set);
        if before.value != after.value {
            value.value.clone_from(&after.value);
        }
        if before.label != after.label {
            value.label.clone_from(&after.label);
        }
        if before.preference != after.preference {
            value.preference = after.preference;
        }
        clash
    };
    let has =
        |values: &[ContactValue], value: &ContactValue| place_of(values, value, says).is_some();
    // The server may have rewritten a value that is gone.
    let added_there = current
        .iter()
        .any(|value| !has(opened, value) && !has(edited, value));
    let (before, mine, theirs) = (
        preferred(opened, says),
        preferred(edited, says),
        preferred(current, says),
    );
    let mut clash = mine != before && theirs != before && mine != theirs;
    for before in opened {
        let after = edited.iter().find(|value| value.key == before.key);
        if after == Some(before) {
            continue;
        }
        match (place_of(current, before, says), after) {
            // It goes, even when the server changed its types meanwhile.
            (Some(place), None) => {
                current.remove(place);
            }
            (Some(place), Some(after)) => clash |= edit(&mut current[place], before, after),
            // Gone or rewritten meanwhile: a new text is still wanted, and
            // another label or preference has nothing left to apply to.
            (None, Some(after)) if says(&before.value) != says(&after.value) => {
                clash |= match place_of(current, after, says) {
                    Some(place) => edit(&mut current[place], before, after),
                    None => {
                        add_value(current, after);
                        true
                    }
                };
            }
            (None, Some(after)) => clash |= !same_set(&before.label, &after.label),
            (None, None) => clash |= added_there,
        }
    }
    for added in edited {
        if !opened.iter().any(|value| value.key == added.key) {
            match place_of(current, added, says) {
                // Both sides added it. No type typed agrees with any.
                Some(place) => {
                    clash |= !has(opened, added)
                        && !added.label.trim().is_empty()
                        && !same_set(&added.label, &current[place].label);
                }
                None => add_value(current, added),
            }
        }
    }
    clash
}

fn add_value(values: &mut Vec<ContactValue>, added: &ContactValue) {
    values.push(ContactValue {
        key: String::new(),
        ..added.clone()
    });
}

/// Save an edited or new contact and return its id. Email addresses and phone
/// numbers come from the value lists; the primary fields are derived. An edit
/// must be based on the entry's current revision.
pub fn save(conn: &Connection, record: &ContactRecord) -> Result<i64> {
    let mut record = record.clone();
    let current = if record.id > 0 {
        let current = open(conn, record.id)?
            .ok_or_else(|| CoreError::Other("Contact no longer exists".into()))?;
        if current.details.revision != record.details.revision {
            return Err(CoreError::Other(
                "Contact changed; reopen it before saving".into(),
            ));
        }
        // The form shows no name while an address or a number stands in for
        // one. Left that way it stays, for as long as the contact has it.
        let parts = record.details.name_parts.as_ref();
        let unnamed =
            record.name.trim().is_empty() && parts.is_none_or(|parts| parts.trimmed().is_empty());
        if unnamed && current.has_stand_in_name() {
            let mut values = record.details.emails.iter().chain(&record.details.phones);
            if values.any(|value| value.value.trim() == current.name.trim()) {
                record.name.clone_from(&current.name);
            }
        }
        let locked = current.details.sync == ContactSync::Conflict || current.details.read_only;
        if locked {
            // Favorites are stored only on this device.
            if same_fields(&current, &record) {
                conn.execute(
                    "UPDATE contact_entries SET is_favorite = ?2, revision = revision + 1
                     WHERE id = ?1",
                    params![current.id, record.is_favorite],
                )?;
                return Ok(current.id);
            }
            return Err(CoreError::Other(
                if current.details.sync == ContactSync::Conflict {
                    "Resolve the contact conflict before editing"
                } else {
                    "This address book is read-only or unavailable"
                }
                .into(),
            ));
        }
        Some(current)
    } else {
        None
    };
    // Addresses typed in the editor are normalized; ones already stored keep
    // the form their address book uses.
    let stored = current
        .as_ref()
        .map_or(&[][..], |current| &current.details.emails[..]);
    for value in &mut record.details.emails {
        if !stored
            .iter()
            .any(|stored| stored.key == value.key && stored.value == value.value)
        {
            value.value = value.value.trim().to_lowercase();
        }
    }
    for value in &mut record.details.phones {
        value.value = value.value.trim().to_owned();
    }
    record
        .details
        .emails
        .retain(|value| !value.value.is_empty());
    record
        .details
        .phones
        .retain(|value| !value.value.is_empty());
    record.refresh_primary_values();
    record.name = record.name.trim().to_owned();
    record.details.name_parts = record.details.name_parts.map(|parts| parts.trimmed());
    if record.name.is_empty()
        && let Some(parts) = &record.details.name_parts
    {
        record.name = contact_name::full_name(parts);
    }
    validate(&record)?;
    let previous_parts = current
        .as_ref()
        .and_then(|current| current.details.name_parts.clone());
    let existing = match current {
        Some(current) => Some((
            current.id,
            conn.query_row(
                "SELECT document FROM contact_entries WHERE id = ?1",
                [current.id],
                |row| row.get::<_, String>(0),
            )?,
        )),
        None => None,
    };
    if record.name.is_empty() {
        record.name = [&record.email, &record.phone]
            .into_iter()
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_default();
    }
    let document = match &existing {
        Some((_, document)) => vcard::update(document, &record)?,
        None => vcard::serialize(&record, &vcard::new_uid()),
    };
    vcard::ensure_size(&document)?;
    let card = Card::parse(document)?;
    let id = store(conn, existing.as_ref().map(|(id, _)| *id), &card)?;
    conn.execute(
        "UPDATE contact_entries SET is_favorite = ?2 WHERE id = ?1",
        params![id, record.is_favorite],
    )?;
    if existing
        .as_ref()
        .is_some_and(|(_, previous)| !vcard::equivalent(previous, card.document()))
    {
        // Outlook takes only the name parts that changed here since the last
        // upload, as this device's copy of the others may be out of date.
        let name_changes = previous_parts
            .zip(card.record().details.name_parts.as_ref())
            .map_or(0, |(before, after)| before.changes(after));
        conn.execute(
            "UPDATE carddav_objects SET dirty = 1, revision = revision + 1, graph_refused = NULL,
               graph_name_changes = CASE dirty WHEN 1 THEN graph_name_changes ELSE 0 END | ?2
             WHERE entry_id = ?1 AND deleted = 0",
            params![id, name_changes],
        )?;
        conn.execute(
            "UPDATE jmap_cards SET dirty = 1, revision = revision + 1, refused = NULL
             WHERE entry_id = ?1 AND deleted = 0",
            [id],
        )?;
    }
    Ok(id)
}

/// Whether the contact `entry` is in one of the address books that `jmap` and
/// `carddav` describe, in SQL. They read the JMAP account it is in as `ja`
/// and the CardDAV address book as `b`.
fn is_in(entry: &str, jmap: &str, carddav: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM jmap_cards j
                  JOIN jmap_contact_accounts ja ON ja.id = j.contact_account_id
                  WHERE j.entry_id = {entry} AND ({jmap}))
          OR EXISTS (SELECT 1 FROM carddav_objects o
                     JOIN carddav_addressbooks b ON b.id = o.addressbook_id
                     WHERE o.entry_id = {entry} AND ({carddav})))"
    )
}

/// Whether the contact `entry` is in an address book of someone else, in SQL
/// (see [`ContactDetails::shared_in`]).
pub(super) fn is_someone_elses(entry: &str) -> String {
    let mailboxes = format!(
        "SELECT a.id FROM accounts a WHERE {}",
        super::accounts::IS_SHARED
    );
    is_in(
        entry,
        &format!("ja.owner_name IS NOT NULL OR ja.account_id IN ({mailboxes})"),
        &format!("b.shared_in = 1 OR b.account_id IN ({mailboxes})"),
    )
}

/// Where an import looks for the contacts that its cards are already, which
/// is where its new ones go (see [`among`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Among {
    /// All but someone else's, which aren't the user's to add to and go once
    /// they stop sharing them.
    Own,
    /// Those of someone who shares theirs, by [`ContactSharer::id`].
    Sharer(i64),
    /// Those of a shared mailbox, by its account.
    Mailbox(i64),
    /// Those in an address book that someone else shares over CardDAV.
    Book(i64),
}

/// Where to look for the contacts of an import whose new ones are to be
/// `new`'s, or to stay on this device.
pub fn among(conn: &Connection, new: Option<NewContactsFor>) -> Result<Among> {
    let Some(new) = new else {
        return Ok(Among::Own);
    };
    if let Some(theirs) = new.shared_by {
        return Ok(Among::Sharer(theirs));
    }
    if super::accounts::is_shared(conn, new.account_id)? {
        return Ok(Among::Mailbox(new.account_id));
    }
    let Some((book, ..)) = super::carddav::new_contact_book(conn, new.account_id)? else {
        return Ok(Among::Own);
    };
    let shared = conn.query_row(
        "SELECT shared_in FROM carddav_addressbooks WHERE id = ?1",
        [book],
        |row| row.get(0),
    )?;
    Ok(if shared {
        Among::Book(book)
    } else {
        Among::Own
    })
}

/// The saved contact an imported card is already: the one `among` those with
/// its UID, else one with any of its email addresses.
pub fn duplicate_of(conn: &Connection, card: &Card, among: Among) -> Result<Option<i64>> {
    let among = |entry: &str| match among {
        Among::Own => format!("NOT {}", is_someone_elses(entry)),
        Among::Sharer(theirs) => is_in(entry, &format!("ja.id = {theirs}"), "0"),
        Among::Mailbox(account_id) => is_in(
            entry,
            &format!("ja.account_id = {account_id} AND ja.owner_name IS NULL"),
            &format!("b.account_id = {account_id}"),
        ),
        Among::Book(book) => is_in(entry, "0", &format!("b.id = {book}")),
    };
    if let Some(uid) = vcard::uid(card.document())
        && let Some(id) = conn
            .query_row(
                &format!(
                    "SELECT id FROM contact_entries WHERE uid = ?1 AND {}
                     ORDER BY id LIMIT 1",
                    among("contact_entries.id")
                ),
                [&uid],
                |row| row.get(0),
            )
            .optional()?
    {
        return Ok(Some(id));
    }
    for email in &card.record().details.emails {
        if let Some(id) = conn
            .query_row(
                &format!(
                    "SELECT contact_id FROM contact_values
                     WHERE kind = 'EMAIL' AND value = ?1 COLLATE NOCASE AND {}
                     ORDER BY contact_id LIMIT 1",
                    among("contact_values.contact_id")
                ),
                [email.value.trim()],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// A saved contact with what an imported card adds to it: addresses and
/// numbers it doesn't have, tags, and the fields it leaves empty. `None`
/// when the card adds nothing.
pub fn merged(saved: &ContactRecord, imported: &ContactRecord) -> Option<ContactRecord> {
    let mut merged = saved.clone();
    for (field, value) in [
        (&mut merged.company, &imported.company),
        (&mut merged.job_title, &imported.job_title),
        (&mut merged.website, &imported.website),
        (&mut merged.birthday, &imported.birthday),
        (&mut merged.postal_address, &imported.postal_address),
        (&mut merged.notes, &imported.notes),
    ] {
        if field.trim().is_empty() && !value.trim().is_empty() {
            field.clone_from(value);
        }
    }
    let mut tags = merged
        .tags
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let known_tags = tags.len();
    for tag in imported.tags.split(',').map(str::trim) {
        if !tag.is_empty() && !tags.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
            tags.push(tag.to_owned());
        }
    }
    if tags.len() > known_tags {
        merged.tags = tags.join(", ");
    }
    let digits = |number: &str| {
        number
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
    };
    for email in &imported.details.emails {
        if !merged
            .details
            .emails
            .iter()
            .any(|known| known.value.trim().eq_ignore_ascii_case(email.value.trim()))
        {
            // The saved contact keeps its preferred address.
            merged.details.emails.push(ContactValue {
                key: String::new(),
                preference: ContactValue::NO_PREFERENCE,
                ..email.clone()
            });
        }
    }
    for phone in &imported.details.phones {
        if !merged
            .details
            .phones
            .iter()
            .any(|known| digits(&known.value) == digits(&phone.value))
        {
            merged.details.phones.push(ContactValue {
                key: String::new(),
                preference: ContactValue::NO_PREFERENCE,
                ..phone.clone()
            });
        }
    }
    (!same_fields(saved, &merged)).then(|| {
        merged.refresh_primary_values();
        merged
    })
}

/// Every saved contact's document, by name, as one vCard file of them.
pub fn export(conn: &Connection) -> Result<(String, usize)> {
    let mut statement =
        conn.prepare("SELECT document FROM contact_entries ORDER BY name COLLATE NOCASE, id")?;
    let documents = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let count = documents.len();
    Ok((documents.concat(), count))
}

/// Delete a saved contact, or forget a mail-derived suggestion. A synced
/// contact stays hidden until the server confirms its deletion. Like an
/// edit, deleting a saved contact must be based on its current revision.
pub fn delete(conn: &Connection, id: i64, revision: i64) -> Result<()> {
    if id < 0 {
        conn.execute("DELETE FROM contacts WHERE id = ?1", [-id])?;
        return Ok(());
    }
    let Some(record) = super::contacts::get_record(conn, id)? else {
        return Ok(());
    };
    if record.details.revision != revision {
        return Err(CoreError::Other(
            "Contact changed; reopen it before deleting".into(),
        ));
    }
    if record.details.sync == ContactSync::Conflict {
        return Err(CoreError::Other(
            "Resolve the contact conflict before deleting".into(),
        ));
    }
    if record.details.read_only {
        return Err(CoreError::Other(
            "This address book is read-only or unavailable".into(),
        ));
    }
    // A contact made here whose JMAP card the server hasn't created is
    // only on this device.
    let pending = conn.execute(
        "UPDATE carddav_objects SET dirty = 1, deleted = 1, revision = revision + 1, graph_refused = NULL
         WHERE entry_id = ?1",
        [id],
    )? + conn.execute(
        "UPDATE jmap_cards SET dirty = 1, deleted = 1, revision = revision + 1, refused = NULL
         WHERE entry_id = ?1 AND remote_id IS NOT NULL",
        [id],
    )?;
    if pending == 0 {
        conn.execute("DELETE FROM contact_entries WHERE id = ?1", [id])?;
    } else {
        conn.execute(
            "UPDATE contact_entries SET revision = revision + 1 WHERE id = ?1",
            [id],
        )?;
    }
    Ok(())
}

pub fn photo_bytes(conn: &Connection, hash: &str) -> Result<Option<Vec<u8>>> {
    conn.query_row(
        "SELECT bytes FROM contact_photos WHERE hash = ?1",
        [hash],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Profile fields of a contact saved by an older version, which kept one
/// email and phone per contact row.
struct LegacyContact {
    name: String,
    email: String,
    phone: String,
    company: String,
    job_title: String,
    website: String,
    birthday: String,
    postal_address: String,
    notes: String,
    tags: String,
    is_favorite: bool,
}

fn legacy_contact(conn: &Connection, id: i64) -> Result<Option<LegacyContact>> {
    conn.query_row(
        "SELECT COALESCE(name, ''), email, phone, company, job_title, website, birthday,
                postal_address, notes, tags, is_favorite
         FROM contacts WHERE id = ?1",
        [id],
        |row| {
            Ok(LegacyContact {
                name: row.get(0)?,
                email: row.get(1)?,
                phone: row.get(2)?,
                company: row.get(3)?,
                job_title: row.get(4)?,
                website: row.get(5)?,
                birthday: row.get(6)?,
                postal_address: row.get(7)?,
                notes: row.get(8)?,
                tags: row.get(9)?,
                is_favorite: row.get(10)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

/// Apply a legacy contact's fields over a parsed card. A changed email or
/// phone replaces the value the old version showed: the first TEL, and the
/// first preferred EMAIL or else the first one.
fn apply_legacy(mut record: ContactRecord, legacy: &LegacyContact) -> ContactRecord {
    if !legacy.name.trim().is_empty() {
        record.name = legacy.name.clone();
    }
    record.company = legacy.company.clone();
    record.job_title = legacy.job_title.clone();
    record.website = legacy.website.clone();
    record.birthday = legacy.birthday.clone();
    record.postal_address = legacy.postal_address.clone();
    record.notes = legacy.notes.clone();
    record.tags = legacy.tags.clone();
    for (values, value, preferred_first) in [
        (&mut record.details.emails, &legacy.email, true),
        (&mut record.details.phones, &legacy.phone, false),
    ] {
        let shown = preferred_first
            .then(|| {
                values
                    .iter()
                    .position(|candidate| candidate.preference == 1)
            })
            .flatten()
            .or((!values.is_empty()).then_some(0));
        if shown.is_some_and(|index| values[index].value.trim().eq_ignore_ascii_case(value))
            || (shown.is_none() && value.is_empty())
        {
            continue;
        }
        match shown {
            Some(index) if value.is_empty() => {
                values.remove(index);
            }
            Some(index) => values[index].value = value.clone(),
            None => values.push(ContactValue {
                value: value.clone(),
                preference: 1,
                ..Default::default()
            }),
        }
    }
    record
}

fn legacy_values(legacy: &LegacyContact) -> ContactRecord {
    let value = |value: &str| {
        (!value.is_empty())
            .then(|| ContactValue {
                value: value.to_owned(),
                preference: ContactValue::NO_PREFERENCE,
                ..Default::default()
            })
            .into_iter()
            .collect()
    };
    let mut record = ContactRecord {
        details: Default::default(),
        id: 0,
        name: legacy.name.clone(),
        email: String::new(),
        phone: String::new(),
        company: legacy.company.clone(),
        job_title: legacy.job_title.clone(),
        website: legacy.website.clone(),
        birthday: legacy.birthday.clone(),
        postal_address: legacy.postal_address.clone(),
        notes: legacy.notes.clone(),
        tags: legacy.tags.clone(),
        is_favorite: legacy.is_favorite,
        interactions: 0,
        last_interacted: None,
        account_ids: Vec::new(),
        is_managed: true,
    };
    record.details.emails = value(&legacy.email);
    record.details.phones = value(&legacy.phone);
    record.refresh_primary_values();
    record
}

fn store_new(conn: &Connection, document: String, favorite: bool) -> Result<i64> {
    let id = store(conn, None, &Card::parse(document)?)?;
    conn.execute(
        "UPDATE contact_entries SET is_favorite = ?2 WHERE id = ?1",
        params![id, favorite],
    )?;
    Ok(id)
}

/// Convert an older database inside migration 13's transaction. Contacts
/// saved in Flectar Mail become local entries. Every cached CardDAV card
/// becomes its own entry, including cards the old directory hid because they
/// had no email address. An edit that was waiting to upload is applied to its
/// card and stays pending; an edit shared by several cards cannot be assigned
/// to one of them, so each of those cards asks the user to choose a version.
/// Nothing is uploaded that was not already waiting to upload.
pub fn migrate(conn: &Connection) -> Result<()> {
    let local = conn
        .prepare(
            "SELECT id FROM contacts c WHERE (is_managed = 1 OR is_favorite = 1)
               AND NOT EXISTS (SELECT 1 FROM legacy_carddav_objects o WHERE o.contact_id = c.id)",
        )?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in local {
        if let Some(legacy) = legacy_contact(conn, id)? {
            let record = legacy_values(&legacy);
            if validate(&record).is_ok() {
                store_new(
                    conn,
                    vcard::serialize(&record, &vcard::new_uid()),
                    legacy.is_favorite,
                )?;
            }
        }
    }

    struct Legacy {
        addressbook_id: i64,
        contact_id: Option<i64>,
        href: String,
        etag: Option<String>,
        card: String,
        remote_exists: bool,
        dirty: bool,
        deleted: bool,
        shared: bool,
    }
    let objects = conn
        .prepare(
            "SELECT addressbook_id, contact_id, href, etag, vcard_raw, remote_exists, dirty, deleted,
                    (SELECT COUNT(*) FROM legacy_carddav_objects s WHERE s.contact_id = o.contact_id) > 1
             FROM legacy_carddav_objects o ORDER BY id",
        )?
        .query_map([], |row| {
            Ok(Legacy {
                addressbook_id: row.get(0)?,
                contact_id: row.get(1)?,
                href: row.get(2)?,
                etag: row.get(3)?,
                card: row.get(4)?,
                remote_exists: row.get(5)?,
                dirty: row.get(6)?,
                deleted: row.get(7)?,
                shared: row.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for object in objects {
        let legacy = object
            .contact_id
            .map(|id| legacy_contact(conn, id))
            .transpose()?
            .flatten();
        let favorite = legacy.as_ref().is_some_and(|legacy| legacy.is_favorite);
        let server = vcard::parse(&object.card);
        // An unsent local change lives only in the legacy contact row.
        let edited = legacy.as_ref().filter(|_| object.dirty && !object.deleted);
        let (entry, conflict, error) = match (server, edited) {
            (Ok(_), None) => (
                Some(store_new(conn, object.card.clone(), favorite)?),
                false,
                None,
            ),
            (Ok(server), Some(legacy)) => {
                let document = vcard::update(&object.card, &apply_legacy(server, legacy))?;
                // Only a resource the server has can be the other side of a
                // conflict.
                let conflict = object.shared && object.remote_exists && object.etag.is_some();
                (Some(store_new(conn, document, favorite)?), conflict, None)
            }
            (Err(error), Some(legacy)) => {
                let record = legacy_values(legacy);
                let uid = vcard::uid(&object.card).unwrap_or_else(vcard::new_uid);
                let entry = validate(&record)
                    .is_ok()
                    .then(|| store_new(conn, vcard::serialize(&record, &uid), favorite))
                    .transpose()?;
                (entry, false, Some(error.to_string()))
            }
            // Deleting a resource does not depend on reading it.
            (Err(_), None) if object.deleted => (None, false, None),
            (Err(error), None) => (None, false, Some(error.to_string())),
        };
        conn.execute(
            "INSERT INTO carddav_objects (addressbook_id, entry_id, href, etag, remote_exists,
               dirty, deleted, conflict_vcard, conflict_etag, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                object.addressbook_id,
                entry,
                object.href,
                object.etag,
                object.remote_exists,
                object.dirty && (entry.is_some() || object.deleted),
                object.deleted,
                conflict.then_some(&object.card),
                object.etag.as_deref().filter(|_| conflict),
                error,
            ],
        )?;
    }

    // Profile fields now live in entries; contacts keeps mail history only.
    conn.execute_batch(
        "DROP TABLE legacy_carddav_objects;
         DROP INDEX idx_contacts_directory;
         DELETE FROM contacts WHERE send_count = 0 AND recv_count = 0;
         ALTER TABLE contacts DROP COLUMN phone;
         ALTER TABLE contacts DROP COLUMN company;
         ALTER TABLE contacts DROP COLUMN job_title;
         ALTER TABLE contacts DROP COLUMN website;
         ALTER TABLE contacts DROP COLUMN birthday;
         ALTER TABLE contacts DROP COLUMN postal_address;
         ALTER TABLE contacts DROP COLUMN notes;
         ALTER TABLE contacts DROP COLUMN tags;
         ALTER TABLE contacts DROP COLUMN is_favorite;
         ALTER TABLE contacts DROP COLUMN is_managed;
         ALTER TABLE contacts DROP COLUMN updated_at;",
    )?;
    Ok(())
}

/// Rewrite the fields of each entry whose card reads differently now that
/// cards are read another way (migrations 94 and 95). An editor saves the
/// fields it was shown, so a field that no longer matches its card would look
/// edited and replace the card's value, and a stale UID would miss the card's
/// duplicates and the server's copy of a kept contact. A card that no longer
/// reads keeps its fields.
pub fn read_again(conn: &Connection) -> Result<()> {
    type Value = (i64, String, String, String, u8);
    // One card at a time, as each may hold a photo.
    let ids = conn
        .prepare("SELECT id FROM contact_entries")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut entry = conn.prepare(
        "SELECT document, name, email, phone, company, job_title, website, birthday,
                postal_address, notes, tags, uid
         FROM contact_entries WHERE id = ?1",
    )?;
    let mut stored_values = conn.prepare(
        "SELECT line, kind, value, label, preference FROM contact_values
         WHERE contact_id = ?1 ORDER BY line, kind",
    )?;
    for id in ids {
        let (document, fields, uid) = entry.query_row([id], |row| {
            let mut fields = Vec::with_capacity(10);
            for column in 1..11 {
                fields.push(row.get::<_, String>(column)?);
            }
            Ok((
                row.get::<_, String>(0)?,
                fields,
                row.get::<_, Option<String>>(11)?,
            ))
        })?;
        let Ok(card) = Card::parse(document) else {
            continue;
        };
        let record = card.record();
        let read = [
            &record.name,
            &record.email,
            &record.phone,
            &record.company,
            &record.job_title,
            &record.website,
            &record.birthday,
            &record.postal_address,
            &record.notes,
            &record.tags,
        ];
        let mut values = Vec::<Value>::new();
        for (kind, list) in [
            ("EMAIL", &record.details.emails),
            ("TEL", &record.details.phones),
        ] {
            for value in list {
                values.push((
                    value.key.parse().unwrap_or(-1),
                    kind.to_owned(),
                    value.value.clone(),
                    value.label.clone(),
                    value.preference,
                ));
            }
        }
        values.sort();
        let stored = stored_values
            .query_map([id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<Value>>>()?;
        if fields.iter().eq(read) && stored == values && uid == vcard::uid(card.document()) {
            continue;
        }
        store(conn, Some(id), &card)?;
    }
    Ok(())
}

/// [`read_again`] once contacts can be kept from an account that was removed
/// (migration 98): one that didn't change here since still counts as such, or
/// it would conflict with its server's when the account is back.
pub fn read_again_with_kept(conn: &Connection) -> Result<()> {
    let unchanged = conn
        .prepare("SELECT id FROM contact_entries WHERE detached_revision = revision")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    read_again(conn)?;
    let mut follow =
        conn.prepare("UPDATE contact_entries SET detached_revision = revision WHERE id = ?1")?;
    for id in unchanged {
        follow.execute([id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        repo::{carddav, contacts},
        testutil,
    };

    fn setup() -> (Connection, i64) {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let book = carddav::upsert_addressbook(
            &conn,
            1,
            "https://dav.example/books/",
            Some("Personal"),
            false,
        )
        .unwrap();
        (conn, book)
    }

    #[test]
    fn a_name_edit_keeps_the_other_parts_and_notes_what_changed() {
        let (conn, book) = setup();
        let document = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Dr. Ada Lovelace\r\nN:Lovelace;Ada;Augusta;Dr.;\r\nEND:VCARD\r\n";
        carddav::apply_remote(
            &conn,
            book,
            "/a.vcf",
            Some("1"),
            &Card::parse(document).unwrap(),
        )
        .unwrap();
        let listed = contacts::list_records(&conn, "", 10).unwrap().remove(0);
        assert_eq!(listed.details.name_parts, None);
        let mut opened = open(&conn, listed.id).unwrap().unwrap();
        let parts = opened.details.name_parts.as_mut().unwrap();
        assert_eq!(parts.middle, "Augusta");
        parts.surname = " King ".into();
        opened.name = "Dr. Ada King".into();
        save(&conn, &opened).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        assert_eq!(pending.name_changes, 0b0_1000);
        assert_eq!(
            pending.document.unwrap(),
            document.replace("Lovelace", "King")
        );
        // A second edit before the upload adds to the first.
        let mut opened = open(&conn, listed.id).unwrap().unwrap();
        opened.details.name_parts.as_mut().unwrap().prefix.clear();
        opened.name = "Ada King".into();
        save(&conn, &opened).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        assert_eq!(pending.name_changes, 0b0_1001);
        carddav::acknowledge_upload(
            &conn,
            pending.id,
            pending.revision,
            Some("2"),
            pending.document.as_deref().unwrap(),
        )
        .unwrap();
        // Saved from a list, which has no parts, the name keeps them.
        let mut listed = contacts::list_records(&conn, "", 10).unwrap().remove(0);
        listed.notes = "Met in Turin".into();
        save(&conn, &listed).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        assert_eq!(pending.name_changes, 0);
        assert!(
            pending
                .document
                .unwrap()
                .contains("N:King;Ada;Augusta;;\r\n")
        );
        // Parts alone make a name.
        let mut new = vcard::parse(&card("new", "")).unwrap();
        new.name.clear();
        new.details.name_parts = Some(crate::models::ContactName {
            given: "Eva".into(),
            surname: "Beck".into(),
            ..Default::default()
        });
        let id = save(&conn, &new).unwrap();
        assert_eq!(open(&conn, id).unwrap().unwrap().name, "Eva Beck");
    }

    #[test]
    fn an_edit_keeps_what_a_sync_changed_meanwhile() {
        let (conn, book) = setup();
        let ada = import(
            &conn,
            book,
            "ada",
            "EMAIL:ada@old.example\r\nEMAIL:ada@home.example\r\nORG:Old\r\n",
        );
        let opened = open(&conn, ada.id).unwrap().unwrap();
        // The server gets a middle name, another company and a number, and
        // loses a line before the addresses.
        let remote = card(
            "ada",
            "EMAIL:ada@old.example\r\nEMAIL:ada@home.example\r\nORG:New\r\n",
        )
        .replace("TEL;TYPE=CELL:123\r\n", "")
        .replace("Family;Given;;", "Family;Given;Middle;")
        .replace("END:", "TEL:456\r\nEND:");
        carddav::apply_remote(
            &conn,
            book,
            "/ada.vcf",
            Some("v2"),
            &Card::parse(remote).unwrap(),
        )
        .unwrap();
        let current = open(&conn, ada.id).unwrap().unwrap();
        assert_ne!(current.details.revision, opened.details.revision);

        // Nothing edited leaves it as it is now.
        assert_eq!(rebase(&opened, &opened, &current).record, current);

        let mut edited = opened.clone();
        edited.notes = "Met in Turin".into();
        edited.details.name_parts.as_mut().unwrap().surname = "King".into();
        edited.name = opened.name.replace("Family", "King");
        edited.details.emails[0].value = "ada@new.example".into();
        edited.details.emails.remove(1);
        edited.details.phones.push(ContactValue {
            value: "789".into(),
            preference: ContactValue::NO_PREFERENCE,
            ..Default::default()
        });
        assert!(save(&conn, &edited).is_err(), "it changed since");
        let id = save_edit(&conn, &opened, &edited).unwrap().unwrap();
        let saved = open(&conn, id).unwrap().unwrap();
        assert_eq!(saved.details.sync, ContactSync::Pending);
        let parts = saved.details.name_parts.clone().unwrap();
        assert_eq!(
            (&*parts.given, &*parts.middle, &*parts.surname),
            ("Given", "Middle", "King")
        );
        assert_eq!((&*saved.company, &*saved.notes), ("New", "Met in Turin"));
        let texts = |values: &[ContactValue]| {
            values
                .iter()
                .map(|value| value.value.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(&saved.details.emails), ["ada@new.example"]);
        assert_eq!(texts(&saved.details.phones), ["456", "789"]);
    }

    /// The contact as opened, and as it is once the server has `remote`.
    fn changed_on_the_server(remote: &str) -> (Connection, ContactRecord) {
        let (conn, book) = setup();
        let ada = import(&conn, book, "ada", "ORG:Old\r\nCATEGORIES:a,b\r\n");
        let opened = open(&conn, ada.id).unwrap().unwrap();
        let remote = Card::parse(remote).unwrap();
        carddav::apply_remote(&conn, book, "/ada.vcf", Some("v2"), &remote).unwrap();
        (conn, opened)
    }

    #[test]
    fn the_same_field_changed_on_both_sides_asks_which_to_keep() {
        type Edit = fn(&mut ContactRecord);
        fn add(edited: &mut ContactRecord, value: &str, label: &str) {
            edited.details.phones.push(ContactValue {
                value: value.into(),
                label: label.into(),
                preference: ContactValue::NO_PREFERENCE,
                ..Default::default()
            });
        }
        let whole = card("ada", "ORG:Old\r\nCATEGORIES:a,b\r\n");
        let cases: [(&str, &str, Edit, bool); 16] = [
            // Only written differently.
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:(1) 2-3",
                |edited| edited.details.phones[0].value = "789".into(),
                false,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:1/2.3",
                |edited| edited.details.phones.clear(),
                false,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=cell:123",
                |edited| edited.details.phones[0].label = "HOME".into(),
                false,
            ),
            (
                "CATEGORIES:a,b",
                "CATEGORIES:B,a",
                |edited| edited.tags = "a, b, c".into(),
                false,
            ),
            // The same number added on both sides.
            (
                "ORG:Old",
                "ORG:Old\r\nTEL;TYPE=HOME:55",
                |edited| add(edited, "5-5", "WORK"),
                true,
            ),
            (
                "ORG:Old",
                "ORG:Old\r\nTEL;TYPE=HOME:55",
                |edited| add(edited, "5-5", "home"),
                false,
            ),
            (
                "ORG:Old",
                "ORG:Old\r\nTEL;TYPE=HOME:55",
                |edited| add(edited, "55", ""),
                false,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:456",
                |edited| edited.details.phones[0].value = "789".into(),
                true,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:456",
                |edited| edited.details.phones[0].value = "456".into(),
                false,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:456",
                |edited| edited.details.phones.clear(),
                true,
            ),
            (
                "TEL;TYPE=CELL:123\r\n",
                "",
                |edited| edited.details.phones.clear(),
                false,
            ),
            (
                "TEL;TYPE=CELL:123",
                "TEL;TYPE=CELL:456",
                |edited| edited.company = "New".into(),
                false,
            ),
            (
                "ORG:Old",
                "ORG:Theirs",
                |edited| edited.company = "Mine".into(),
                true,
            ),
            (
                "ORG:Old",
                "ORG:Same",
                |edited| edited.company = "Same".into(),
                false,
            ),
            (
                "N:Family;",
                "N:Theirs;",
                |edited| edited.details.name_parts.as_mut().unwrap().surname = "Mine".into(),
                true,
            ),
            (
                "N:Family;Given;",
                "N:Family;Theirs;",
                |edited| edited.details.name_parts.as_mut().unwrap().surname = "Mine".into(),
                false,
            ),
        ];
        for (from, to, edit, asks) in cases {
            let (conn, opened) = changed_on_the_server(&whole.replace(from, to));
            let mut edited = opened.clone();
            edit(&mut edited);
            let id = save_edit(&conn, &opened, &edited).unwrap().unwrap();
            let saved = open(&conn, id).unwrap().unwrap();
            assert_eq!(
                saved.details.sync == ContactSync::Conflict,
                asks,
                "{from} to {to}: {saved:?}"
            );
        }
    }

    #[test]
    fn a_number_is_told_by_its_digits_and_an_address_by_its_letters() {
        let value = |key: &str, value: &str, label: &str| ContactValue {
            key: key.into(),
            value: value.into(),
            label: label.into(),
            preference: ContactValue::NO_PREFERENCE,
        };
        let said = |values: &[ContactValue]| {
            values
                .iter()
                .map(|value| format!("{} {}", value.value, value.label))
                .collect::<Vec<_>>()
        };
        // The server's writing stays when only the type is edited.
        let mut current = vec![value("4", "12-3", "CELL")];
        let opened = [value("1", "123", "CELL")];
        let edited = [value("1", "123", "HOME")];
        assert!(!rebase_values(&opened, &edited, &mut current, number));
        assert_eq!(said(&current), ["12-3 HOME"]);
        // The one removed goes, not one that is the same in other writing.
        let twice = [value("1", "1 23", "CELL"), value("2", "123", "HOME")];
        let mut current = twice.to_vec();
        assert!(!rebase_values(&twice, &twice[..1], &mut current, number));
        assert_eq!(said(&current), ["1 23 CELL"]);
        // A hyphen makes another address.
        let mut current = vec![value("1", "a-b@example.test", "")];
        let edited = [value("", "ab@example.test", "")];
        assert!(!rebase_values(&[], &edited, &mut current, address));
        assert_eq!(said(&current), ["a-b@example.test ", "ab@example.test "]);
    }

    #[test]
    fn either_version_of_a_field_changed_on_both_sides_can_be_kept() {
        let theirs = card("ada", "ORG:Old\r\n").replace("CELL:123", "CELL:456");
        for keep_mine in [true, false] {
            let (conn, opened) = changed_on_the_server(&theirs);
            let mut edited = opened.clone();
            edited.details.phones[0].value = "789".into();
            let id = save_edit(&conn, &opened, &edited).unwrap().unwrap();
            let phones = || {
                let record = open(&conn, id).unwrap().unwrap();
                let phones = record.details.phones.iter();
                phones.map(|phone| phone.value.clone()).collect::<Vec<_>>()
            };
            assert_eq!(phones(), ["789"], "the form shows what was typed");
            assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
            let revision = open(&conn, id).unwrap().unwrap().details.revision;
            carddav::resolve_conflict(&conn, id, revision, keep_mine).unwrap();
            assert_eq!(phones(), [if keep_mine { "789" } else { "456" }]);
            let pending = carddav::pending_uploads(&conn, 1).unwrap();
            assert_eq!(pending.len(), usize::from(keep_mine));
            assert!(
                pending
                    .iter()
                    .all(|upload| upload.etag.as_deref() == Some("v2"))
            );
        }
    }

    /// A change of its own that waits to upload is no change of the server's.
    #[test]
    fn two_edits_on_this_device_never_ask() {
        let (conn, book) = setup();
        let opened = open(&conn, import(&conn, book, "ada", "").id)
            .unwrap()
            .unwrap();
        for phone in ["456", "789"] {
            let mut edited = opened.clone();
            edited.details.phones[0].value = phone.into();
            let id = save_edit(&conn, &opened, &edited).unwrap().unwrap();
            let saved = open(&conn, id).unwrap().unwrap();
            assert_eq!(saved.details.sync, ContactSync::Pending);
        }
    }

    #[test]
    fn a_number_or_address_that_stands_in_for_a_name_stays() {
        let (conn, book) = setup();
        let unnamed = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:+39 011 123\r\nN:;;;;\r\nEMAIL;PREF=1:ada@home.example\r\nEMAIL:ada@work.example\r\nTEL:+39 011 123\r\nEND:VCARD\r\n";
        let put = |etag: &str, document: &str| {
            let document = Card::parse(document).unwrap();
            carddav::apply_remote(&conn, book, "/ada.vcf", Some(etag), &document).unwrap();
        };
        put("v1", unnamed);
        let id = conn
            .query_row("SELECT entry_id FROM carddav_objects", [], |r| r.get(0))
            .unwrap();
        // As the form holds it.
        let form = || {
            let mut opened = open(&conn, id).unwrap().unwrap();
            opened.clear_stand_in_name();
            assert_eq!(opened.name, "");
            opened
        };
        let name = || contacts::get_record(&conn, id).unwrap().unwrap().name;
        let mut edited = form();
        edited.notes = "Met in Turin".into();
        save_edit(&conn, &form(), &edited).unwrap();
        assert_eq!(name(), "+39 011 123");

        put(
            "v2",
            &unnamed.replace("FN:+39 011 123", "FN:ada@home.example"),
        );
        conn.execute("UPDATE carddav_objects SET dirty=0,conflict_vcard=NULL", [])
            .unwrap();
        put(
            "v3",
            &unnamed.replace("FN:+39 011 123", "FN:ada@home.example"),
        );
        let mut edited = form();
        edited.details.emails[0].preference = ContactValue::NO_PREFERENCE;
        edited.details.emails[1].preference = 1;
        save_edit(&conn, &form(), &edited).unwrap();
        assert_eq!(name(), "ada@home.example");
        // Once the address is gone, the next one stands in.
        let mut edited = form();
        edited
            .details
            .emails
            .retain(|email| email.value != "ada@home.example");
        save_edit(&conn, &form(), &edited).unwrap();
        assert_eq!(name(), "ada@work.example");

        // A star is only on this device, so an address book that takes no
        // changes doesn't stand in its way.
        conn.execute("UPDATE carddav_addressbooks SET read_only=1", [])
            .unwrap();
        let mut starred = form();
        starred.is_favorite = true;
        save_edit(&conn, &form(), &starred).unwrap();
        assert!(open(&conn, id).unwrap().unwrap().is_favorite);
    }

    /// Clients that show N alone would show no name otherwise.
    #[test]
    fn a_name_without_parts_is_the_given_name_in_a_carddav_book_only() {
        let (conn, _) = setup();
        let mut record = Card::parse(card("ada", "")).unwrap().record().clone();
        record.id = 0;
        record.name = "Acme Widgets GmbH".into();
        record.details.name_parts = Some(Default::default());
        let document = |id: i64| -> String {
            conn.query_row(
                "SELECT document FROM contact_entries WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        let here = save(&conn, &record).unwrap();
        assert!(document(here).contains("FN:Acme Widgets GmbH\r\nN:;;;;\r\n"));
        carddav::attach_contact_made_here(&conn, 1, here).unwrap();
        assert!(document(here).contains("FN:Acme Widgets GmbH\r\nN:;Acme Widgets GmbH;;;\r\n"));
        let outlook = carddav::CardDavConfig {
            account_id: 1,
            kind: crate::models::CardDavKind::Microsoft,
            base_url: String::new(),
            username: "me".into(),
            principal_url: None,
            home_set_url: String::new(),
            enabled: true,
            last_error: None,
        };
        carddav::upsert_config(&conn, &outlook).unwrap();
        let outlook = save(&conn, &record).unwrap();
        carddav::attach_contact_made_here(&conn, 1, outlook).unwrap();
        assert!(document(outlook).contains("N:;;;;\r\n"));
    }

    #[test]
    fn a_new_contacts_destination_is_the_book_it_is_saved_to() {
        let (conn, personal) = setup();
        // First by name, but saving goes by the order they were found in.
        carddav::upsert_addressbook(
            &conn,
            1,
            "https://dav.example/archive/",
            Some("Archive"),
            false,
        )
        .unwrap();
        let named = |account_id| {
            let new = NewContactsFor {
                account_id,
                shared_by: None,
            };
            let (whose, name) = destination(&conn, new).unwrap()?;
            assert_eq!(whose, new);
            Some(name)
        };
        assert_eq!(named(1).as_deref(), Some("Personal"));
        let ada = Card::parse(card("ada", "")).unwrap();
        let ada = store(&conn, None, &ada).unwrap();
        assert!(carddav::attach_new_contact(&conn, 1, ada).unwrap());
        let book: i64 = conn
            .query_row(
                "SELECT addressbook_id FROM carddav_objects WHERE entry_id=?1",
                [ada],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(book, personal);
        // An account with no address book keeps it on this device.
        assert_eq!(named(2), None);
    }

    #[test]
    fn a_suggestion_from_a_shared_mailbox_stays_out_of_its_address_book() {
        let (conn, _) = setup();
        let saved = |id| {
            let mut record = vcard::parse(&card("zoe", "")).unwrap();
            record.id = id;
            record.account_ids = vec![1];
            let saved = save(&conn, &record).unwrap();
            attach_new(&conn, &record, saved).unwrap();
            let saved = contacts::get_record(&conn, saved).unwrap().unwrap();
            saved.details.sync
        };
        assert_eq!(saved(-7), ContactSync::Pending);
        testutil::share_account(&conn, 1);
        assert_eq!(saved(-7), ContactSync::Local);
        // One made among its contacts is meant for it.
        assert_eq!(saved(0), ContactSync::Pending);
    }

    fn card(uid: &str, extra: &str) -> String {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Person {uid}\r\nN:Family;Given;;;\r\nTEL;TYPE=CELL:123\r\n{extra}END:VCARD\r\n"
        )
    }

    fn import(conn: &Connection, book: i64, uid: &str, extra: &str) -> ContactRecord {
        let doc = card(uid, extra);
        let href = format!("/{uid}.vcf");
        carddav::apply_remote(
            conn,
            book,
            &href,
            Some("v1"),
            &Card::parse(doc.clone()).unwrap(),
        )
        .unwrap();
        let id = conn
            .query_row(
                "SELECT entry_id FROM carddav_objects WHERE href=?1",
                [href],
                |r| r.get(0),
            )
            .unwrap();
        contacts::get_record(conn, id).unwrap().unwrap()
    }

    fn edit(conn: &Connection, record: &ContactRecord) -> ContactRecord {
        let id = save(conn, record).unwrap();
        contacts::get_record(conn, id).unwrap().unwrap()
    }

    fn email(value: &str) -> ContactValue {
        ContactValue {
            value: value.into(),
            preference: ContactValue::NO_PREFERENCE,
            ..Default::default()
        }
    }

    #[test]
    fn phone_only_people_stay_distinct_and_gain_email_without_changing_identity() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        let b = import(&conn, book, "b", "");
        assert_ne!(a.id, b.id);
        assert_eq!(a.details.sync, ContactSync::Synced);
        assert_eq!(a.details.source.as_deref(), Some("Personal · me@test.dev"));
        assert!(
            contacts::suggest(&conn, "Person", None, false, 20)
                .unwrap()
                .is_empty()
        );
        a.details.emails.push(email("person@example.test"));
        let saved = edit(&conn, &a);
        assert_eq!(saved.id, a.id);
        assert_eq!(saved.email, "person@example.test");
        assert_eq!(saved.details.sync, ContactSync::Pending);
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(pending.len(), 1);
        let doc = pending[0].document.as_deref().unwrap();
        assert!(doc.contains("UID:a\r\n"));
        assert!(doc.contains("N:Family;Given;;;\r\n"));
        assert!(doc.contains("TEL;TYPE=CELL:123\r\n"));
        assert_eq!(
            contacts::suggest(&conn, "Person", None, false, 20)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn shared_email_never_merges_entries_from_different_books() {
        let (conn, book) = setup();
        let second =
            carddav::upsert_addressbook(&conn, 1, "https://dav.example/work/", Some("Work"), false)
                .unwrap();
        let mut a = import(&conn, book, "a", "EMAIL:shared@example.test\r\n");
        let b = import(&conn, second, "b", "EMAIL:shared@example.test\r\n");
        assert_ne!(a.id, b.id);
        a.name = "Changed".into();
        edit(&conn, &a);
        assert_eq!(carddav::pending_uploads(&conn, 1).unwrap().len(), 1);
        assert_eq!(
            contacts::get_record(&conn, b.id).unwrap().unwrap().name,
            b.name
        );
        assert_eq!(
            contacts::suggest(&conn, "shared", None, false, 20)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn upload_acknowledgement_cannot_clear_a_newer_edit() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "First edit".into();
        let mut a = edit(&conn, &a);
        let sent = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        a.name = "Second edit".into();
        edit(&conn, &a);
        carddav::acknowledge_upload(
            &conn,
            sent.id,
            sent.revision,
            Some("v2"),
            sent.document.as_deref().unwrap(),
        )
        .unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].etag.as_deref(), Some("v2"));
        assert!(
            pending[0]
                .document
                .as_deref()
                .unwrap()
                .contains("Second edit")
        );
        assert_eq!(
            contacts::get_record(&conn, a.id).unwrap().unwrap().name,
            "Second edit"
        );
    }

    #[test]
    fn acknowledgement_stores_the_servers_normalized_document() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "Edited".into();
        edit(&conn, &a);
        let sent = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        let stored = sent
            .document
            .unwrap()
            .replace("END:VCARD", "PRODID:server\r\nEND:VCARD");
        carddav::acknowledge_upload(&conn, sent.id, sent.revision, Some("v2"), &stored).unwrap();
        let record = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(record.details.sync, ContactSync::Synced);
        let document: String = conn
            .query_row(
                "SELECT document FROM contact_entries WHERE id=?1",
                [a.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(document.contains("PRODID:server"));
    }

    #[test]
    fn a_lost_upload_response_is_recognized_when_the_server_returns_it() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "Uploaded".into();
        edit(&conn, &a);
        let sent = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        let document = sent.document.unwrap();
        carddav::apply_remote(
            &conn,
            book,
            "/a.vcf",
            Some("v2"),
            &Card::parse(document.clone()).unwrap(),
        )
        .unwrap();
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
        let record = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(record.name, "Uploaded");
        assert_eq!(record.details.sync, ContactSync::Synced);
    }

    #[test]
    fn conflicts_keep_both_versions_until_the_user_chooses() {
        let (conn, book) = setup();
        for keep_local in [true, false] {
            let uid = if keep_local { "local" } else { "server" };
            let href = format!("/{uid}.vcf");
            let mut a = import(&conn, book, uid, "");
            a.name = "Local".into();
            let a = edit(&conn, &a);
            let remote = card(uid, "NOTE:Server edit\r\n");
            carddav::apply_remote(
                &conn,
                book,
                &href,
                Some("v2"),
                &Card::parse(remote.clone()).unwrap(),
            )
            .unwrap();
            let current = contacts::get_record(&conn, a.id).unwrap().unwrap();
            assert_eq!(current.name, "Local");
            assert_eq!(current.details.sync, ContactSync::Conflict);
            let mut renamed = current.clone();
            renamed.name = "Edited during conflict".into();
            assert!(save(&conn, &renamed).is_err());
            assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
            assert!(
                carddav::resolve_conflict(&conn, a.id, a.details.revision, keep_local).is_err()
            );
            carddav::resolve_conflict(&conn, a.id, current.details.revision, keep_local).unwrap();
            let resolved = contacts::get_record(&conn, a.id).unwrap().unwrap();
            if keep_local {
                let pending = carddav::pending_uploads(&conn, 1).unwrap();
                assert_eq!(pending[0].etag.as_deref(), Some("v2"));
                assert!(pending[0].document.as_deref().unwrap().contains("FN:Local"));
                assert_eq!(resolved.details.sync, ContactSync::Pending);
                // Upload the kept version so the next case starts clean.
                carddav::acknowledge_upload(
                    &conn,
                    pending[0].id,
                    pending[0].revision,
                    Some("v3"),
                    pending[0].document.as_deref().unwrap(),
                )
                .unwrap();
            } else {
                assert_eq!(resolved.name, "Person server");
                assert_eq!(resolved.notes, "Server edit");
                assert_eq!(resolved.details.sync, ContactSync::Synced);
            }
        }
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
    }

    #[test]
    fn a_server_edit_during_a_pending_deletion_requires_a_choice() {
        let (conn, book) = setup();
        let a = import(&conn, book, "a", "");
        delete(&conn, a.id, a.details.revision).unwrap();
        assert!(contacts::get_record(&conn, a.id).unwrap().is_none());
        let server = card("a", "NOTE:Server edit\r\n");
        carddav::apply_remote(
            &conn,
            book,
            "/a.vcf",
            Some("v2"),
            &Card::parse(server.clone()).unwrap(),
        )
        .unwrap();
        let conflict = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(conflict.details.sync, ContactSync::Conflict);
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
        carddav::resolve_conflict(&conn, a.id, conflict.details.revision, false).unwrap();
        let restored = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(restored.notes, "Server edit");
        assert_eq!(restored.details.sync, ContactSync::Synced);
    }

    #[test]
    fn a_server_deletion_of_an_edited_contact_requires_a_choice() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "Edited".into();
        edit(&conn, &a);
        carddav::remove_remote(&conn, book, "/a.vcf").unwrap();
        let conflict = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(conflict.details.sync, ContactSync::Conflict);
        carddav::resolve_conflict(&conn, a.id, conflict.details.revision, true).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert!(!pending[0].remote_exists);
        assert_eq!(pending[0].etag, None);
    }

    #[test]
    fn unavailable_books_keep_unsynced_edits_and_removal_keeps_them_locally() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "Unsynced".into();
        edit(&conn, &a);
        let clean = import(&conn, book, "clean", "");
        carddav::retain_addressbooks(&conn, 1, &Default::default(), &[]).unwrap();
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
        let record = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert!(record.details.read_only);
        assert_eq!(record.details.sync, ContactSync::Unavailable);
        let mut renamed = record.clone();
        renamed.name = "Edited while unavailable".into();
        assert!(save(&conn, &renamed).is_err());
        // Favorites are local, so they can still change.
        let mut favorite = record.clone();
        favorite.is_favorite = true;
        assert!(edit(&conn, &favorite).is_favorite);
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());

        carddav::disconnect(&conn, 1).unwrap();
        let record = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert!(!record.details.read_only);
        assert_eq!(record.name, "Unsynced");
        assert_eq!(record.details.source, None);
        assert_eq!(record.details.sync, ContactSync::Detached);
        let clean = contacts::get_record(&conn, clean.id).unwrap().unwrap();
        assert_eq!(clean.details.sync, ContactSync::Local);
        edit(&conn, &clean);
    }

    #[test]
    fn account_removal_keeps_work_but_does_not_resurrect_deletions() {
        let (conn, book) = setup();
        let mut kept = import(&conn, book, "kept", "");
        kept.name = "Offline edit".into();
        edit(&conn, &kept);
        let removed = import(&conn, book, "removed", "");
        delete(&conn, removed.id, removed.details.revision).unwrap();
        conn.execute("DELETE FROM accounts WHERE id=1", []).unwrap();
        let records = contacts::list_records(&conn, "", 20).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "Offline edit");
        assert_eq!(records[0].details.sync, ContactSync::Detached);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM contact_entries", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(
            conn.prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn stale_editors_cannot_overwrite_newer_changes() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        let stale = a.clone();
        a.name = "New".into();
        edit(&conn, &a);
        assert!(save(&conn, &stale).is_err());
        assert!(delete(&conn, i64::MAX, 0).is_ok());
    }

    #[test]
    fn new_contacts_upload_under_their_own_uid_and_round_trip_repeated_values() {
        let (conn, _) = setup();
        let mut record = vcard::parse(&card("draft", "")).unwrap();
        record.id = 0;
        record.name.clear();
        record.details.name_parts = Some(Default::default());
        let saved = edit(&conn, &record);
        assert_eq!(saved.name, "123");
        assert_eq!(saved.details.sync, ContactSync::Local);
        assert!(carddav::attach_new_contact(&conn, 1, saved.id).unwrap());
        let pending = carddav::pending_uploads(&conn, 1).unwrap().remove(0);
        let document = pending.document.unwrap();
        let uid = vcard::uid(&document).unwrap();
        assert_ne!(uid, "draft");
        assert_eq!(
            pending.href,
            format!("/books/{}.vcf", uid.trim_start_matches("urn:uuid:"))
        );
        assert!(!pending.remote_exists);

        let mut saved = contacts::get_record(&conn, saved.id).unwrap().unwrap();
        assert_eq!(saved.details.sync, ContactSync::Pending);
        saved.details.emails.push(ContactValue {
            value: "person@example.test".into(),
            label: "WORK".into(),
            preference: 1,
            ..Default::default()
        });
        let saved = edit(&conn, &saved);
        assert_eq!(saved.email, "person@example.test");
        let doc = carddav::pending_uploads(&conn, 1)
            .unwrap()
            .pop()
            .unwrap()
            .document
            .unwrap();
        assert!(doc.contains("EMAIL;TYPE=WORK,PREF:person@example.test"));
        assert_eq!(vcard::parse(&doc).unwrap().phone, "123");
        assert!(carddav::object_etags(&conn, 1).unwrap().is_empty());
    }

    #[test]
    fn labels_cannot_inject_properties_and_oversized_edits_are_rejected() {
        let (conn, book) = setup();
        let mut record = import(&conn, book, "a", "EMAIL:a@example.test\r\n");
        record.details.emails[0].label = "WORK\r\nX-INJECT:yes".into();
        assert!(save(&conn, &record).is_err());
        record.details.emails[0].label = "WORK".into();
        record.notes = "n".repeat(vcard::MAX_VCARD_BYTES);
        assert!(save(&conn, &record).is_err());
        assert!(carddav::pending_uploads(&conn, 1).unwrap().is_empty());
        record.notes.clear();
        record.name.clear();
        record.details.emails.clear();
        record.details.phones.clear();
        assert!(save(&conn, &record).is_err());
    }

    #[test]
    fn photos_are_stored_once_and_released_with_their_last_entry() {
        let (conn, book) = setup();
        let photo = "PHOTO;ENCODING=b;TYPE=PNG:AAAB\r\n";
        let a = import(&conn, book, "a", photo);
        let b = import(&conn, book, "b", photo);
        let hash = a.details.photo_hash.clone().unwrap();
        assert_eq!(b.details.photo_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(photo_bytes(&conn, &hash).unwrap(), Some(vec![0, 0, 1]));
        carddav::remove_remote(&conn, book, "/a.vcf").unwrap();
        assert!(photo_bytes(&conn, &hash).unwrap().is_some());
        carddav::remove_remote(&conn, book, "/b.vcf").unwrap();
        assert_eq!(photo_bytes(&conn, &hash).unwrap(), None);
    }

    #[test]
    fn local_contacts_are_deleted_immediately_and_suggestions_are_forgotten() {
        let (conn, _) = setup();
        let mut record = vcard::parse(&card("local", "")).unwrap();
        record.id = 0;
        let saved = edit(&conn, &record);
        delete(&conn, saved.id, saved.details.revision).unwrap();
        assert!(contacts::get_record(&conn, saved.id).unwrap().is_none());
        conn.execute(
            "INSERT INTO contacts (id, email, send_count) VALUES (7, 'seen@example.test', 1)",
            [],
        )
        .unwrap();
        let suggestion = contacts::get_record(&conn, -7).unwrap().unwrap();
        assert_eq!(suggestion.details.emails[0].value, "seen@example.test");
        delete(&conn, -7, 0).unwrap();
        assert!(contacts::get_record(&conn, -7).unwrap().is_none());
    }
    #[test]
    fn a_failed_download_does_not_lock_a_conflict_or_churn_it() {
        let (conn, book) = setup();
        let mut a = import(&conn, book, "a", "");
        a.name = "Local".into();
        edit(&conn, &a);
        carddav::record_resource_error(&conn, book, "/a.vcf", None, "HTTP 500").unwrap();
        assert!(
            contacts::get_record(&conn, a.id)
                .unwrap()
                .unwrap()
                .details
                .read_only
        );
        let remote = Card::parse(card("a", "NOTE:Server edit\r\n")).unwrap();
        carddav::apply_remote(&conn, book, "/a.vcf", Some("v2"), &remote).unwrap();
        let conflict = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(conflict.details.sync, ContactSync::Conflict);
        assert!(!conflict.details.read_only);
        // Downloading the same server version again changes nothing.
        carddav::apply_remote(&conn, book, "/a.vcf", Some("v2"), &remote).unwrap();
        let again = contacts::get_record(&conn, a.id).unwrap().unwrap();
        assert_eq!(again.details.revision, conflict.details.revision);
        carddav::resolve_conflict(&conn, a.id, again.details.revision, true).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(pending[0].etag.as_deref(), Some("v2"));
    }

    #[test]
    fn reconnecting_links_kept_contacts_instead_of_duplicating_them() {
        let (conn, book) = setup();
        let clean = import(&conn, book, "clean", "");
        let edited = import(&conn, book, "edited", "");
        carddav::disconnect(&conn, 1).unwrap();
        let mut edited = contacts::get_record(&conn, edited.id).unwrap().unwrap();
        edited.name = "Changed while disconnected".into();
        edit(&conn, &edited);

        let book = carddav::upsert_addressbook(
            &conn,
            1,
            "https://dav.example/books/",
            Some("Personal"),
            false,
        )
        .unwrap();
        for uid in ["clean", "edited"] {
            let server = Card::parse(card(uid, "")).unwrap();
            carddav::apply_remote(&conn, book, &format!("/{uid}.vcf"), Some("v1"), &server)
                .unwrap();
        }
        assert_eq!(contacts::list_records(&conn, "", 20).unwrap().len(), 2);
        let clean = contacts::get_record(&conn, clean.id).unwrap().unwrap();
        assert_eq!(clean.details.sync, ContactSync::Synced);
        let edited = contacts::get_record(&conn, edited.id).unwrap().unwrap();
        assert_eq!(edited.name, "Changed while disconnected");
        assert_eq!(edited.details.sync, ContactSync::Conflict);
        carddav::resolve_conflict(&conn, edited.id, edited.details.revision, true).unwrap();
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].href, "/edited.vcf");
        assert!(pending[0].remote_exists);
    }

    fn add_account(conn: &Connection, id: i64, email: &str) {
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (?1,?2,'generic','password',?2,'h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            params![id, email],
        )
        .unwrap();
    }

    /// Syncs a card with each UID into `book`, and returns the contact each
    /// one went to.
    fn sync_cards(conn: &Connection, book: i64, uids: &[&str]) -> Vec<i64> {
        uids.iter()
            .map(|uid| {
                let href = format!("/{uid}.vcf");
                let server = Card::parse(card(uid, "")).unwrap();
                carddav::apply_remote(conn, book, &href, Some("v1"), &server).unwrap();
                conn.query_row(
                    "SELECT entry_id FROM carddav_objects WHERE addressbook_id=?1 AND href=?2",
                    params![book, href],
                    |row| row.get(0),
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn another_accounts_card_does_not_take_over_a_kept_contact() {
        let (conn, book) = setup();
        let kept = import(&conn, book, "kept", "");
        let local = store(&conn, None, &Card::parse(card("local", "")).unwrap()).unwrap();
        carddav::disconnect(&conn, 1).unwrap();
        add_account(&conn, 2, "other@test.dev");
        let other =
            carddav::upsert_addressbook(&conn, 2, "https://other.example/books/", None, false)
                .unwrap();

        let linked = sync_cards(&conn, other, &["kept", "local"]);
        assert!(!linked.contains(&kept.id), "{linked:?}");
        assert!(!linked.contains(&local), "{linked:?}");
        for id in [kept.id, local] {
            let record = contacts::get_record(&conn, id).unwrap().unwrap();
            assert_eq!(record.details.sync, ContactSync::Local, "{id}");
        }
        assert_eq!(contacts::list_records(&conn, "", 20).unwrap().len(), 4);
    }

    #[test]
    fn an_account_added_back_links_the_contacts_kept_from_it() {
        let (conn, book) = setup();
        let kept = import(&conn, book, "kept", "");
        let local = store(&conn, None, &Card::parse(card("local", "")).unwrap()).unwrap();
        super::super::accounts::delete(&conn, 1).unwrap();
        // The same address, written another way, under a new id.
        add_account(&conn, 3, "Me@Test.dev");
        let book = carddav::upsert_addressbook(
            &conn,
            3,
            "https://dav.example/books/",
            Some("Personal"),
            false,
        )
        .unwrap();

        let linked = sync_cards(&conn, book, &["kept", "local"]);
        assert_eq!(linked[0], kept.id);
        assert_ne!(linked[1], local, "a contact made here stays apart");
        let kept = contacts::get_record(&conn, kept.id).unwrap().unwrap();
        assert_eq!(kept.details.sync, ContactSync::Synced);
        let detached_from: Option<String> = conn
            .query_row(
                "SELECT detached_from FROM contact_entries WHERE id=?1",
                [kept.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(detached_from, None);
        assert_eq!(contacts::list_records(&conn, "", 20).unwrap().len(), 3);
    }

    /// A server lists the address books of a mailbox shared with the account
    /// along with the account's own.
    #[test]
    fn contacts_of_a_shared_mailboxs_book_are_kept_from_the_mailbox() {
        // As Stalwart and Cyrus name them.
        for [own, theirs] in [
            [
                "card/me%40test.dev/default/",
                "card/team%40test.dev/default/",
            ],
            [
                "user/me@test.dev/Default/",
                "user/me@test.dev/team@test.dev.Default/",
            ],
        ] {
            let (conn, _) = setup();
            add_account(&conn, 2, "team@test.dev");
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'jmap';
                 UPDATE accounts SET settings_json = json_set(settings_json,
                     '$.connection.oauthLoginEmail', 'Me@test.dev') WHERE id = 2;",
            )
            .unwrap();
            let book = |path: &str| {
                let url = format!("https://dav.example/{path}");
                carddav::upsert_addressbook(&conn, 1, &url, None, false).unwrap()
            };
            // One of them is in both books, as a card copied over keeps its
            // UID.
            let mine = sync_cards(&conn, book(own), &["mine", "both"]);
            let shared = sync_cards(&conn, book(theirs), &["shared", "both"]);
            carddav::disconnect(&conn, 1).unwrap();
            let kept_from = |id: i64| {
                conn.query_row(
                    "SELECT detached_from FROM contact_entries WHERE id=?1",
                    [id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .unwrap()
            };
            assert_eq!(kept_from(mine[1]).as_deref(), Some("me@test.dev"));
            assert_eq!(kept_from(shared[1]).as_deref(), Some("team@test.dev"));
            // The account's books link each its own when they are back,
            // whichever comes first, though the mailbox is gone since.
            crate::db::repo::accounts::delete(&conn, 2).unwrap();
            assert_eq!(kept_from(shared[1]).as_deref(), Some("team@test.dev"));
            for (path, uid, kept) in [(theirs, "shared", shared), (own, "mine", mine)] {
                assert_eq!(
                    sync_cards(&conn, book(path), &[uid, "both"]),
                    kept,
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn cards_read_again_rewrite_only_the_entries_that_read_differently() {
        let (conn, book) = setup();
        let components = import(
            &conn,
            book,
            "components",
            "ADR:;;123 Main Street;Town;;;;;;;123;Main Street;;;;;;\r\n",
        );
        let plain = import(&conn, book, "plain", "ADR:;;1 Main St;Town;;;\r\n");
        // The fields an older version stored, which an editor would save.
        conn.execute(
            "UPDATE contact_entries SET postal_address = ?2, folded = 'stale' WHERE id = ?1",
            params![components.id, "123 Main Street, Town, 123, Main Street"],
        )
        .unwrap();

        read_again(&conn).unwrap();
        let reread = contacts::get_record(&conn, components.id).unwrap().unwrap();
        assert_eq!(reread.postal_address, "123 Main Street, Town");
        assert_eq!(reread.details.revision, components.details.revision + 1);
        let folded: String = conn
            .query_row(
                "SELECT folded FROM contact_entries WHERE id = ?1",
                [components.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_ne!(folded, "stale");
        let untouched = contacts::get_record(&conn, plain.id).unwrap().unwrap();
        assert_eq!(untouched.details.revision, plain.details.revision);
        assert_eq!(untouched.postal_address, "1 Main St, Town");
    }
}
