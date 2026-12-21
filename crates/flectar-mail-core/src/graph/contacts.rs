//! Two-way Microsoft Graph sync for a signed-in user's personal Outlook contacts.
//! The account's address book worker serializes pulls and uploads. Only a
//! complete pull can advance the per-folder cursors or infer removals.
mod client;
pub(crate) mod mapping;
#[cfg(test)]
mod tests;
mod upload;

use self::client::{Client, Collection};
use crate::db::{
    Db,
    repo::graph_contacts::{self as store, Book, Pull, Remote, Session},
};
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::Provider;
use crate::oauth::{providers::MS_CONTACTS_SCOPE, tokens::TokenProvider};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use url::Url;

fn invalid(what: &str) -> CoreError {
    CoreError::Network(format!("Microsoft Graph returned an invalid {what}"))
}

pub(crate) async fn probe(account: i64, tokens: &TokenProvider, token: String) -> Result<()> {
    Client::new(account, tokens, token).probe().await
}

pub(crate) async fn sync(
    db: &Db,
    bus: &EventBus,
    tokens: &TokenProvider,
    account: i64,
) -> Result<()> {
    let state = db.read(move |conn| store::state(conn, account)).await?;
    let token = tokens
        .access_token_for_scope(account, Provider::Microsoft, MS_CONTACTS_SCOPE)
        .await?;
    let mut sync = Sync {
        db,
        session: state.session,
        client: Client::new(account, tokens, token),
        changed: false,
    };
    let result = async {
        // Recover interrupted creations before any new server ids can be
        // imported as separate entries.
        for creation in state.outstanding {
            sync.recover(creation).await?;
        }
        let (cursor, pulls) = sync.pull(state.folders, state.folder_delta).await?;
        let (changed, uploads) = sync
            .write(move |conn, s| store::apply(conn, s, &cursor, pulls))
            .await?;
        sync.changed |= changed;
        for pending in uploads {
            sync.upload(pending).await?;
        }
        Ok(())
    }
    .await;
    if sync.changed {
        bus.emit(CoreEvent::ContactsUpdated {
            account_id: account,
        });
    }
    result
}

struct Sync<'a> {
    db: &'a Db,
    session: Session,
    client: Client<'a>,
    changed: bool,
}

fn item_url(folder: Option<&str>, id: &str) -> Result<Url> {
    let mut url = Collection::Contacts(folder).url()?;
    url.path_segments_mut().unwrap().push(id);
    Ok(url)
}

impl Sync<'_> {
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, &Session) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let session = self.session.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                session.check(&tx)?;
                let result = f(&tx, &session)?;
                tx.commit()?;
                Ok(result)
            })
            .await
    }

    fn remote(&self, id: &str, value: &Value) -> Result<Remote> {
        Ok(Remote {
            tag: mapping::version(value)?,
            card: mapping::card(value, &mapping::uid(&self.session.email, id))?,
        })
    }

    async fn pull(
        &mut self,
        mut books: BTreeMap<Option<String>, Book>,
        saved: Option<String>,
    ) -> Result<(String, Vec<Pull>)> {
        let folders = self
            .client
            .delta(Collection::Folders, saved.as_deref())
            .await?;
        if folders.full {
            books.retain(|id, _| {
                id.is_none() || id.as_ref().is_some_and(|id| folders.items.contains_key(id))
            });
        }
        for (id, item) in folders.items {
            let Some(folder) = item else {
                books.remove(&Some(id));
                continue;
            };
            let name = folder["displayName"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| invalid("contact folder name"))?;
            books
                .entry(Some(id))
                .or_insert_with(|| Book {
                    name: String::new(),
                    cursor: None,
                })
                .name = name.to_owned();
        }
        books.entry(None).or_insert_with(|| Book {
            name: store::DEFAULT_NAME.into(),
            cursor: None,
        });
        let mut pulls = Vec::new();
        let mut seen = HashSet::new();
        for (folder, book) in books {
            let collection = Collection::Contacts(folder.as_deref());
            let batch = self
                .client
                .delta(collection, book.cursor.as_deref())
                .await?;
            let mut changes = BTreeMap::new();
            for (id, item) in batch.items {
                let Some(mut item) = item else {
                    changes.insert(id, None);
                    continue;
                };
                // Delta can return just the changed properties. Never
                // interpret omitted fields as user deletions.
                if !mapping::complete(&item) || (!batch.full && mapping::sparse(&item)) {
                    let url = item_url(folder.as_deref(), &id)?;
                    let Some(current) = self.client.get(&url, &id).await? else {
                        changes.insert(id, None);
                        continue;
                    };
                    item = current;
                }
                if !seen.insert(id.clone()) {
                    // A move crossed two independent snapshots. Retry the
                    // round instead of guessing which copy should win.
                    return Err(invalid("duplicate Outlook contact across folders"));
                }
                let remote = self.remote(&id, &item)?;
                changes.insert(id, Some(remote));
            }
            pulls.push(Pull {
                url: collection.url()?.into(),
                folder,
                name: book.name,
                cursor: batch.cursor,
                full: batch.full,
                changes,
            });
        }
        Ok((folders.cursor, pulls))
    }
}
