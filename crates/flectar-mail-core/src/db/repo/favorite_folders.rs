//! The folders kept at the top of the sidebar (#1486). Each account's settings
//! name its own by path, with the place each has among those of all accounts,
//! so Flectar Mail Sync joins the changes of two devices one by one, and they
//! go with the account. Mail kept on this device has no settings of an
//! account: its favorites are in the app's, and stay on this device as well.
//!
//! A favorite whose folder isn't here just now keeps its place and isn't
//! listed: the server may have left the folder out once, or this device may
//! not have read the account's folders yet.

use super::folders::Folder;
use super::{accounts, folders, local, settings};
use crate::error::{CoreError, Result};
use crate::models::roles;
use rusqlite::{Connection, params};
use std::collections::BTreeMap;

/// How far apart new places are, so that a folder moved between two others
/// finds one of its own and theirs stay.
const STEP: i64 = 1 << 20;

/// The name every protocol's Inbox has here. The servers' own differ.
const INBOX: &str = "INBOX";

/// One favorite, and its place among them all.
struct Favorite {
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
fn all(conn: &Connection) -> Result<Vec<Favorite>> {
    let mut favorites = Vec::new();
    let mut add = |account_id: i64, account: &str, places: BTreeMap<String, i64>| {
        favorites.extend(places.into_iter().map(|(name, place)| Favorite {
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

/// The folder an account's settings mean by `name`, if it's here.
fn folder_id(conn: &Connection, account_id: i64, name: &str) -> Result<Option<i64>> {
    if name == INBOX
        && let Some(inbox) = folders::by_role(conn, account_id, roles::INBOX)?
    {
        return Ok(Some(inbox.id));
    }
    folders::id_at(conn, account_id, name)
}

/// The favorite folders this device has, by id, in the order they show.
pub fn list(conn: &Connection) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    for favorite in all(conn)? {
        if let Some(id) = folder_id(conn, favorite.account_id, &favorite.name)?
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    Ok(ids)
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

fn folder(conn: &Connection, folder_id: i64) -> Result<Folder> {
    folders::get(conn, folder_id)?.ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))
}

/// Add a folder below the other favorites. One that is there already stays
/// where it is.
pub fn add(conn: &Connection, folder_id: i64) -> Result<()> {
    if list(conn)?.contains(&folder_id) {
        return Ok(());
    }
    place(conn, folder_id, None)
}

/// Put a folder above the favorite `before`, or below them all, and add it if
/// it isn't a favorite yet. The others keep their places.
pub fn place(conn: &Connection, folder_id: i64, before: Option<i64>) -> Result<()> {
    if before == Some(folder_id) {
        return Ok(());
    }
    let moved = folder(conn, folder_id)?;
    let name = name_of(&moved);
    let mut others = all(conn)?;
    others.retain(|favorite| favorite.account_id != moved.account_id || favorite.name != name);
    let mut index = others.len();
    if let Some(before) = before {
        let before = folder(conn, before)?;
        let below = name_of(&before);
        index = others
            .iter()
            .position(|favorite| favorite.account_id == before.account_id && favorite.name == below)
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
        return update(conn, moved.account_id, |places| {
            places.insert(name.to_owned(), free);
        });
    }
    // No room between the two: all get new places, in the same order.
    others.insert(
        index,
        Favorite {
            account_id: moved.account_id,
            account: String::new(),
            name: name.to_owned(),
            place: 0,
        },
    );
    let mut places = BTreeMap::<i64, BTreeMap<String, i64>>::new();
    for (place, favorite) in (0..).step_by(STEP as usize).zip(others) {
        places
            .entry(favorite.account_id)
            .or_default()
            .insert(favorite.name, place);
    }
    for (account_id, new) in places {
        update(conn, account_id, |places| *places = new)?;
    }
    Ok(())
}

/// Take a folder off the favorites.
pub fn remove(conn: &Connection, folder_id: i64) -> Result<()> {
    let folder = folder(conn, folder_id)?;
    update(conn, folder.account_id, |places| {
        places.remove(name_of(&folder));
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

/// The account's favorite folders by id, with the names its settings have for
/// them. [`follow`] takes them once the server's names are here.
pub(super) fn of_account(conn: &Connection, account_id: i64) -> Result<Vec<(i64, String)>> {
    let mut held = Vec::new();
    for favorite in all(conn)? {
        if favorite.account_id == account_id
            && let Some(id) = folder_id(conn, account_id, &favorite.name)?
        {
            held.push((id, favorite.name));
        }
    }
    Ok(held)
}

/// Favorites follow folders that got another name on a server that tells
/// folders apart by an id. One whose folder is gone keeps its name.
pub(super) fn follow(conn: &Connection, account_id: i64, held: &[(i64, String)]) -> Result<()> {
    let mut names = BTreeMap::new();
    for (folder_id, name) in held {
        if let Some(folder) = folders::get(conn, *folder_id)?
            && name_of(&folder) != name
        {
            names.insert(name.as_str(), name_of(&folder).to_owned());
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    rename(conn, account_id, |name| {
        Some(names.get(name).cloned().unwrap_or_else(|| name.to_owned()))
    })
}
