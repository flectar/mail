//! The folders kept at the top of the sidebar (#1486), and the labels of Gmail
//! accounts, which are their folders. Each account's settings name its own by
//! path, with the place each has among those of all accounts, so Flectar Mail
//! Sync joins the changes of two devices one by one, and they go with the
//! account. Mail kept on this device has no settings of an account: its
//! favorites are in the app's, and stay on this device as well.
//!
//! A favorite whose folder isn't here just now keeps its place and isn't
//! listed: the server may have left the folder out once, or this device may
//! not have read the account's folders yet.

use super::folders::Folder;
use super::{accounts, folders, labels, local, settings};
use crate::error::{CoreError, Result};
use crate::models::{Favorite, Label, MailProtocol, roles};
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeMap;

/// How far apart new places are, so that a folder moved between two others
/// finds one of its own and theirs stay.
const STEP: i64 = 1 << 20;

/// The name every protocol's Inbox has here. The servers' own differ.
const INBOX: &str = "INBOX";

/// One favorite, and its place among them all.
struct Kept {
    account_id: i64,
    /// Settles equal places the same way on every device.
    account: String,
    name: String,
    place: i64,
}

/// The name an account's settings have for a folder.
fn name_of(folder: &Folder) -> &str {
    if folder.role.as_deref() == Some(roles::INBOX) {
        INBOX
    } else {
        &folder.path
    }
}

/// The favorites of all accounts in the order they show, those without a
/// folder just now too.
fn all(conn: &Connection) -> Result<Vec<Kept>> {
    let mut favorites = Vec::new();
    let mut add = |account_id: i64, account: &str, places: BTreeMap<String, i64>| {
        favorites.extend(places.into_iter().map(|(name, place)| Kept {
            account_id,
            account: account.to_owned(),
            name,
            place,
        }));
    };
    let kept = conn
        .prepare_cached(
            "SELECT id, email, json_extract(settings_json, '$.favoriteFolders') AS kept
             FROM accounts WHERE mail_protocol <> 'local' AND kept <> '{}'",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<Vec<(i64, String, String)>>>()?;
    for (account_id, email, kept) in kept {
        add(
            account_id,
            &email.to_lowercase(),
            serde_json::from_str(&kept)?,
        );
    }
    if let Some(account_id) = local::id(conn)? {
        add(account_id, "", settings::get(conn)?.device_favorite_folders);
    }
    favorites.sort_by(|a, b| {
        (a.place, &a.account, &a.name, a.account_id).cmp(&(
            b.place,
            &b.account,
            &b.name,
            b.account_id,
        ))
    });
    Ok(favorites)
}

/// The folder or Gmail label an account's settings mean by `name`, if it's
/// here.
fn find(conn: &Connection, account_id: i64, name: &str) -> Result<Option<Favorite>> {
    if name == INBOX
        && let Some(inbox) = folders::by_role(conn, account_id, roles::INBOX)?
    {
        return Ok(Some(Favorite::Folder(inbox.id)));
    }
    // The sidebar shows a Gmail account's labels in place of their folders.
    let label = conn
        .prepare_cached(
            "SELECT l.id FROM labels l JOIN accounts a ON a.id = l.owner_account_id
             WHERE a.id = ?1 AND a.mail_protocol = 'gmail' AND l.is_auto = 0 AND l.name = ?2
             ORDER BY l.id LIMIT 1",
        )?
        .query_row((account_id, name), |row| row.get(0))
        .optional()?;
    if let Some(id) = label {
        return Ok(Some(Favorite::Label(id)));
    }
    Ok(folders::id_at(conn, account_id, name)?.map(Favorite::Folder))
}

/// The account of a Gmail label. Other labels have none here.
fn gmail_account(conn: &Connection, label: &Label) -> Result<Option<i64>> {
    let Some(account_id) = label.owner_account_id.filter(|_| !label.is_auto) else {
        return Ok(None);
    };
    let account = accounts::get(conn, account_id)?;
    Ok(account
        .filter(|account| account.mail_protocol == MailProtocol::Gmail)
        .map(|account| account.id))
}

/// The account a favorite is in, and the name its settings have for it.
fn named(conn: &Connection, favorite: Favorite) -> Result<Option<(i64, String)>> {
    match favorite {
        Favorite::Folder(id) => {
            Ok(folders::get(conn, id)?
                .map(|folder| (folder.account_id, name_of(&folder).to_owned())))
        }
        Favorite::Label(id) => {
            let Some(label) = labels::get(conn, id)? else {
                return Ok(None);
            };
            Ok(gmail_account(conn, &label)?.map(|account_id| (account_id, label.name)))
        }
    }
}

fn existing(conn: &Connection, favorite: Favorite) -> Result<(i64, String)> {
    named(conn, favorite)?.ok_or_else(|| CoreError::NotFound(format!("{favorite:?}")))
}

/// The favorites this device has, in the order they show.
pub fn list(conn: &Connection) -> Result<Vec<Favorite>> {
    let mut here = Vec::new();
    for kept in all(conn)? {
        if let Some(favorite) = find(conn, kept.account_id, &kept.name)?
            && !here.contains(&favorite)
        {
            here.push(favorite);
        }
    }
    Ok(here)
}

/// Change the favorites of one account as `change` says.
fn update(
    conn: &Connection,
    account_id: i64,
    change: impl FnOnce(&mut BTreeMap<String, i64>),
) -> Result<()> {
    if let Some(mut config) = accounts::get_config(conn, account_id)? {
        let before = config.settings.favorite_folders.clone();
        change(&mut config.settings.favorite_folders);
        if config.settings.favorite_folders != before {
            accounts::set_settings(conn, account_id, &config.settings)?;
        }
    } else if local::id(conn)? == Some(account_id) {
        let mut settings = settings::get(conn)?;
        let before = settings.device_favorite_folders.clone();
        change(&mut settings.device_favorite_folders);
        if settings.device_favorite_folders != before {
            settings::set(conn, &settings)?;
        }
    }
    Ok(())
}

/// Add a folder or label below the other favorites. One that is there already
/// stays where it is.
pub fn add(conn: &Connection, favorite: Favorite) -> Result<()> {
    if list(conn)?.contains(&favorite) {
        return Ok(());
    }
    place(conn, favorite, None)
}

/// Put a folder or label above the favorite `before`, or below them all, and
/// add it if it isn't a favorite yet. The others keep their places.
pub fn place(conn: &Connection, moved: Favorite, before: Option<Favorite>) -> Result<()> {
    if before == Some(moved) {
        return Ok(());
    }
    let (account_id, name) = existing(conn, moved)?;
    let mut others = all(conn)?;
    others.retain(|kept| kept.account_id != account_id || kept.name != name);
    let mut index = others.len();
    if let Some(before) = before {
        let (below_account, below) = existing(conn, before)?;
        index = others
            .iter()
            .position(|kept| kept.account_id == below_account && kept.name == below)
            .unwrap_or(index);
    }
    let above = index.checked_sub(1).map(|above| others[above].place);
    let below = others.get(index).map(|below| below.place);
    let free = match (above, below) {
        (None, None) => Some(0),
        (Some(above), None) => above.checked_add(STEP),
        (None, Some(below)) => below.checked_sub(STEP),
        (Some(above), Some(below)) => {
            Some(i64::midpoint(above, below)).filter(|free| above < *free && *free < below)
        }
    };
    if let Some(free) = free {
        return update(conn, account_id, |places| {
            places.insert(name, free);
        });
    }
    // No room between the two: all get new places, in the same order.
    others.insert(
        index,
        Kept {
            account_id,
            account: String::new(),
            name,
            place: 0,
        },
    );
    let mut places = BTreeMap::<i64, BTreeMap<String, i64>>::new();
    for (place, kept) in (0..).step_by(STEP as usize).zip(others) {
        places
            .entry(kept.account_id)
            .or_default()
            .insert(kept.name, place);
    }
    for (account_id, new) in places {
        update(conn, account_id, |places| *places = new)?;
    }
    Ok(())
}

/// Take a folder or label off the favorites.
pub fn remove(conn: &Connection, favorite: Favorite) -> Result<()> {
    let (account_id, name) = existing(conn, favorite)?;
    update(conn, account_id, |places| {
        places.remove(&name);
    })
}

/// Give the account's favorites the names `renamed` returns for theirs, and
/// drop those it returns none for.
pub(super) fn rename(
    conn: &Connection,
    account_id: i64,
    renamed: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    update(conn, account_id, |places| {
        *places = std::mem::take(places)
            .into_iter()
            .filter_map(|(name, place)| Some((renamed(&name)?, place)))
            .collect();
    })
}

/// A Gmail label's favorite takes its new name, or leaves with the label.
pub(super) fn rename_label(conn: &Connection, id: i64, new: Option<&str>) -> Result<()> {
    let Some((account_id, old)) = named(conn, Favorite::Label(id))? else {
        return Ok(());
    };
    rename(conn, account_id, |name| {
        if name == old {
            new.map(str::to_owned)
        } else {
            Some(name.to_owned())
        }
    })
}

/// The account's favorites that are here, with the names its settings have
/// for them. [`follow`] takes them once the server's names are here.
pub(crate) fn of_account(conn: &Connection, account_id: i64) -> Result<Vec<(Favorite, String)>> {
    let mut held = Vec::new();
    for kept in all(conn)? {
        if kept.account_id == account_id
            && let Some(favorite) = find(conn, account_id, &kept.name)?
        {
            held.push((favorite, kept.name));
        }
    }
    Ok(held)
}

/// Favorites follow folders and labels that got another name on a server that
/// tells them apart by an id. One whose folder is gone keeps its name.
pub(crate) fn follow(
    conn: &Connection,
    account_id: i64,
    held: &[(Favorite, String)],
) -> Result<()> {
    let mut names = BTreeMap::new();
    for (favorite, name) in held {
        if let Some((_, new)) = named(conn, *favorite)?
            && new != *name
        {
            names.insert(name.as_str(), new);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    rename(conn, account_id, |name| {
        Some(names.get(name).cloned().unwrap_or_else(|| name.to_owned()))
    })
}
