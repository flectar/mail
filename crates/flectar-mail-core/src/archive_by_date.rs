//! Archiving by date: the folders for years and months in an Archive.

use std::collections::{BTreeSet, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{
    Core, child_folder_in,
    db::repo,
    error::{CoreError, Result},
    models::{MailProtocol, roles},
};

/// Held while folders are made, so that two archivings at once don't both
/// ask the server for the same one.
static MAKING_FOLDERS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Which folders an account's archived mail goes to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArchiveBy {
    /// The Archive itself.
    #[default]
    OneFolder,
    /// One in it for the year of the message.
    Year,
    /// One for the month, in the one for the year.
    Month,
}

impl ArchiveBy {
    /// The names of the folders in the Archive that mail of `date` goes to,
    /// outermost first, as Thunderbird names them.
    fn names(self, date: i64) -> Vec<String> {
        // A date out of the calendar's range has no year to file it under.
        let Some(date) = chrono::DateTime::from_timestamp_millis(date) else {
            return Vec::new();
        };
        let date = date.with_timezone(&chrono::Local);
        let year = || date.format("%Y").to_string();
        match self {
            Self::OneFolder => Vec::new(),
            Self::Year => vec![year()],
            Self::Month => vec![year(), date.format("%Y-%m").to_string()],
        }
    }
}

/// Where a message is archived.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    account_id: i64,
    /// The account's Archive.
    archive: i64,
    names: Vec<String>,
}

/// Where archiving puts each of an account's `messages`, if the account
/// divides its Archive.
fn places(conn: &Connection, account_id: i64, messages: &[i64]) -> Result<Vec<(i64, Place)>> {
    // Gmail archives mail by taking its Inbox label off.
    let Some(account) = repo::accounts::get_config(conn, account_id)?.filter(|account| {
        account.settings.archive_by != ArchiveBy::OneFolder
            && account.mail_protocol != MailProtocol::Gmail
    }) else {
        return Ok(Vec::new());
    };
    let Some(archive) = repo::folders::destination(conn, account_id, roles::ARCHIVE)? else {
        return Ok(Vec::new());
    };
    let mut places = Vec::new();
    for message in messages {
        let date = conn.query_row(
            "SELECT date FROM messages WHERE id = ?1",
            [message],
            |row| row.get(0),
        )?;
        let place = Place {
            account_id,
            archive: archive.id,
            names: account.settings.archive_by.names(date),
        };
        places.push((*message, place));
    }
    Ok(places)
}

/// The folder by date of each of an account's `messages`, where there is one
/// already.
pub(crate) fn folders(
    conn: &Connection,
    account_id: i64,
    messages: &[i64],
) -> Result<HashMap<i64, i64>> {
    let mut folders = HashMap::new();
    'messages: for (message, place) in places(conn, account_id, messages)? {
        let mut folder = place.archive;
        for name in &place.names {
            match child_folder_in(conn, account_id, Some(folder), name)? {
                Some(child) => folder = child,
                None => continue 'messages,
            }
        }
        folders.insert(message, folder);
    }
    Ok(folders)
}

impl Core {
    pub async fn archive_by(&self, account_id: i64) -> Result<ArchiveBy> {
        self.db
            .read(move |conn| {
                let account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                Ok(account.settings.archive_by)
            })
            .await
    }

    pub async fn set_archive_by(&self, account_id: i64, archive_by: ArchiveBy) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut account = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                account.settings.archive_by = archive_by;
                repo::accounts::set_settings(&tx, account_id, &account.settings)?;
                tx.commit()?;
                Ok(account.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Makes the folders by date that archiving needs and that aren't there
    /// yet, on the server too. `scopes` are conversations, or some messages
    /// of theirs.
    pub(crate) async fn make_archive_folders(
        &self,
        scopes: Vec<(i64, Option<Vec<i64>>)>,
    ) -> Result<()> {
        let places = self
            .db
            .read(move |conn| {
                let mut needed = BTreeSet::new();
                for (thread_id, only) in scopes {
                    let mut statement = conn.prepare_cached(
                        "SELECT id, account_id FROM messages WHERE thread_id = ?1",
                    )?;
                    let found = statement
                        .query_map([thread_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
                    // A conversation is one account's.
                    let Some(&(_, account_id)) = found.first() else {
                        continue;
                    };
                    // The mail that archiving moves.
                    let mut messages = Vec::new();
                    for (message, _) in found {
                        let chosen = only.as_ref().is_none_or(|only| only.contains(&message));
                        if chosen
                            && repo::messages::filed_in(conn, message)?
                                .iter()
                                .any(|(_, role)| {
                                    matches!(role.as_deref(), Some(roles::INBOX | roles::DRAFTS))
                                })
                        {
                            messages.push(message);
                        }
                    }
                    let places = places(conn, account_id, &messages)?;
                    needed.extend(places.into_iter().map(|(_, place)| place));
                }
                Ok(needed)
            })
            .await?;
        if places.is_empty() {
            return Ok(());
        }
        let _making = MAKING_FOLDERS.lock().await;
        for place in places {
            let mut folder = place.archive;
            for name in place.names {
                let existing = self
                    .child_folder(place.account_id, Some(folder), &name)
                    .await?;
                folder = match existing {
                    Some(child) => child,
                    None => {
                        self.create_folder_in(place.account_id, Some(folder), name)
                            .await?
                    }
                };
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "archive_by_date_tests.rs"]
mod tests;
