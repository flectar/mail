//! Contacts of JMAP accounts (RFC 9610). Their cards are kept as vCards
//! through the RFC 9555 conversion, so the contact layer treats them like
//! the cards of CardDAV address books. This side reads them: the account's
//! address books, and the cards in those the user subscribed to.

use super::client::{self, Answer, CORE_CAPABILITY, ConnectedClient};
use crate::carddav::vcard::Card;
use crate::db::repo::{self, jmap_contacts::Book};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::now_ms;
use crate::sync::engine::SyncCtx;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub(crate) const CAPABILITY: &str = "urn:ietf:params:jmap:contacts";
const USING: [&str; 2] = [CORE_CAPABILITY, CAPABILITY];
/// The most objects one call gets, as Stalwart refuses more than 500.
const PAGE: usize = 500;
const MAX_LISTING_RESTARTS: usize = 3;
const MAX_CHANGE_PAGES: usize = 10_000;

/// The methods of one type of object, and the properties its gets ask for,
/// all of them when `None`.
struct Kind {
    changes: &'static str,
    get: &'static str,
    properties: Option<&'static [&'static str]>,
}

const BOOKS: Kind = Kind {
    changes: "AddressBook/changes",
    get: "AddressBook/get",
    properties: Some(&[
        "id",
        "name",
        "sortOrder",
        "isDefault",
        "isSubscribed",
        "myRights",
    ]),
};

const CARDS: Kind = Kind {
    changes: "ContactCard/changes",
    get: "ContactCard/get",
    properties: None,
};

/// What a /changes call told, with the objects it created or updated.
struct Changes {
    objects: Vec<Value>,
    destroyed: Vec<String>,
    state: String,
    more: bool,
}

/// The session account that holds the user's contacts, when the server
/// offers them. Cyrus leaves the capability out of an account that has no
/// address book.
pub(crate) fn remote_account(connected: &ConnectedClient) -> Option<String> {
    let session = connected.client.session();
    if !session.has_capability(CAPABILITY) {
        return None;
    }
    let (_, id) = session
        .primary_accounts()
        .find(|(capability, _)| capability.as_str() == CAPABILITY)?;
    session.account(id)?.capability(CAPABILITY)?;
    Some(id.clone())
}

/// Brings the account's contacts up to date with its server, unless CardDAV
/// syncs them, as the same cards would show twice. Mail syncs whatever
/// happens here, so this records its own failures. Returns whether it
/// succeeded.
pub(crate) async fn sync(ctx: &SyncCtx, account_id: i64, connected: &ConnectedClient) -> bool {
    let outcome = sync_contacts(ctx, account_id, connected).await;
    let error = outcome.as_ref().err().map(ToString::to_string);
    if let Err(error) = &outcome {
        tracing::warn!(account_id, %error, "JMAP contacts failed");
    }
    if let Err(error) = ctx
        .db
        .write(move |conn| {
            repo::jmap_contacts::finish(conn, account_id, error.as_deref(), now_ms())
        })
        .await
    {
        tracing::warn!(account_id, %error, "JMAP contacts sync unrecorded");
    }
    let succeeded = outcome.is_ok();
    // A sync that failed may have changed some contacts first.
    if outcome.unwrap_or(true) {
        ctx.bus.emit(CoreEvent::ContactsUpdated { account_id });
    }
    succeeded
}

/// Returns whether the contacts changed.
async fn sync_contacts(ctx: &SyncCtx, account_id: i64, c: &ConnectedClient) -> Result<bool> {
    let carddav = ctx
        .db
        .read(move |conn| Ok(repo::carddav::get_config(conn, account_id)?.is_some()))
        .await?;
    if carddav {
        return ctx
            .db
            .write(move |conn| repo::jmap_contacts::forget(conn, account_id))
            .await;
    }
    let Some(remote) = remote_account(c) else {
        return ctx
            .db
            .write(move |conn| repo::jmap_contacts::set_available(conn, account_id, false))
            .await;
    };
    let opened = remote.clone();
    let state = ctx
        .db
        .write(move |conn| repo::jmap_contacts::open(conn, account_id, &opened))
        .await?;
    let source = Source {
        ctx,
        account_id,
        c,
        remote: &remote,
        page: page_size(c),
    };
    let (Some(book_state), Some(card_state)) = (state.book_state, state.card_state) else {
        // The first sync, or one after a listing that didn't finish, lists
        // everything.
        let (changed, _) = source.store_books(source.list_books().await?, true).await?;
        return Ok(source.list_cards().await? || changed);
    };
    // One request asks for the changes of both.
    let mut calls = source.change_calls(&BOOKS, &book_state, 0);
    calls.extend(source.change_calls(&CARDS, &card_state, 3));
    let mut answers = source.calls(calls).await?.into_iter();
    let books = read_changes(&BOOKS, &mut answers)?;
    let cards = read_changes(&CARDS, &mut answers)?;
    let (mut changed, widened) = match books {
        Some(books) if !books.more => source.store_books(books, false).await?,
        // Address books are few, so any doubt lists them again.
        _ => source.store_books(source.list_books().await?, true).await?,
    };
    changed |= match cards {
        // Cards of an address book the user subscribed to again were left
        // out, and no change of cards tells of them.
        Some(cards) if !widened => match source.follow_cards(card_state, cards).await? {
            Some(changed) => changed,
            None => source.list_cards().await?,
        },
        _ => source.list_cards().await?,
    };
    Ok(changed)
}

/// Gets at most this many objects in one call.
fn page_size(c: &ConnectedClient) -> usize {
    c.client
        .session()
        .core_capabilities()
        .map_or(256, |core| core.max_objects_in_get())
        .clamp(1, PAGE)
}

/// One account's contacts on its server.
struct Source<'a> {
    ctx: &'a SyncCtx,
    account_id: i64,
    c: &'a ConnectedClient,
    remote: &'a str,
    page: usize,
}

impl Source<'_> {
    async fn calls(&self, calls: Vec<(&str, Value)>) -> Result<Vec<Answer>> {
        self.c.calls(&USING, calls).await.map_err(client::map_error)
    }

    /// A /changes call of `kind` since `since` and gets of what it created
    /// and updated, to go at position `first` of a request. At most a page
    /// of changes comes at once, so the gets keep to the server's limit.
    fn change_calls(&self, kind: &Kind, since: &str, first: usize) -> Vec<(&'static str, Value)> {
        let get = |path: &str| {
            let mut get = json!({
                "accountId": self.remote,
                "#ids": {"resultOf": format!("c{first}"), "name": kind.changes, "path": path},
            });
            if let Some(properties) = kind.properties {
                get["properties"] = json!(properties);
            }
            get
        };
        vec![
            (
                kind.changes,
                json!({"accountId": self.remote, "sinceState": since, "maxChanges": self.page}),
            ),
            (kind.get, get("/created")),
            (kind.get, get("/updated")),
        ]
    }

    /// Every address book of the account, as changes that leave none out.
    async fn list_books(&self) -> Result<Changes> {
        let get = json!({"accountId": self.remote, "ids": null, "properties": BOOKS.properties});
        let answer = self.calls(vec![(BOOKS.get, get)]).await?.remove(0);
        let response = done(answer, BOOKS.get)?;
        Ok(Changes {
            state: text(&response, "state", BOOKS.get)?,
            objects: list(response),
            destroyed: Vec::new(),
            more: false,
        })
    }

    /// Stores changed address books, or with `listed`, every one there is.
    /// Returns whether contacts changed, and whether the user subscribed to
    /// an address book that was left out.
    async fn store_books(&self, books: Changes, listed: bool) -> Result<(bool, bool)> {
        let Changes {
            objects,
            destroyed,
            state,
            ..
        } = books;
        let books = objects.iter().filter_map(book).collect::<Vec<_>>();
        let account_id = self.account_id;
        self.ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let put = repo::jmap_contacts::put_books(&tx, account_id, &books)?;
                let removed = if listed {
                    let ids = books
                        .iter()
                        .map(|book| book.remote_id.clone())
                        .collect::<Vec<_>>();
                    repo::jmap_contacts::remove_books(&tx, account_id, &ids, true)?
                } else {
                    repo::jmap_contacts::remove_books(&tx, account_id, &destroyed, false)?
                };
                repo::jmap_contacts::relink_cards(&tx, account_id)?;
                let hidden = repo::jmap_contacts::remove_unsubscribed(&tx, account_id)?;
                repo::jmap_contacts::set_book_state(&tx, account_id, &state)?;
                tx.commit()?;
                Ok((put.changed || removed || hidden, put.widened))
            })
            .await
    }

    /// Applies changes of cards since `since`, and follows those after
    /// them while the server has more. Returns whether a card changed, or
    /// `None` when the server can't tell the changes any more.
    async fn follow_cards(&self, mut since: String, mut changes: Changes) -> Result<Option<bool>> {
        let mut changed = false;
        for _ in 0..MAX_CHANGE_PAGES {
            let Changes {
                objects,
                destroyed,
                state,
                more,
            } = changes;
            changed |= self.apply(objects, destroyed, Some(state.clone())).await?;
            if !more {
                return Ok(Some(changed));
            }
            if state == since {
                return Err(CoreError::Jmap(
                    "ContactCard/changes did not advance its state while reporting more changes"
                        .into(),
                ));
            }
            since = state;
            let calls = self.change_calls(&CARDS, &since, 0);
            let mut answers = self.calls(calls).await?.into_iter();
            changes = match read_changes(&CARDS, &mut answers)? {
                Some(changes) => changes,
                None => return Ok(None),
            };
        }
        Err(CoreError::Jmap(
            "ContactCard/changes exceeded the pagination safety limit".into(),
        ))
    }

    /// Lists every card in pages, starting over when the listing changes
    /// underneath, and removes those the server no longer has. The state
    /// is read first, so changes made while paging come next time.
    async fn list_cards(&self) -> Result<bool> {
        let mut changed = false;
        'restart: for _ in 0..MAX_LISTING_RESTARTS {
            let mut listed: Vec<String> = Vec::new();
            let mut state: Option<String> = None;
            let mut query_state: Option<String> = None;
            let mut expected_total: Option<u64> = None;
            loop {
                let position = listed.len();
                let mut calls = Vec::new();
                if state.is_none() {
                    calls.push((CARDS.get, json!({"accountId": self.remote, "ids": []})));
                }
                let query = format!("c{}", calls.len());
                calls.push((
                    "ContactCard/query",
                    json!({
                        "accountId": self.remote, "position": position, "limit": self.page,
                        "calculateTotal": true,
                    }),
                ));
                calls.push((
                    CARDS.get,
                    json!({
                        "accountId": self.remote,
                        "#ids": {"resultOf": query, "name": "ContactCard/query", "path": "/ids"},
                    }),
                ));
                let mut answers = self.calls(calls).await?.into_iter();
                let mut answer = || answers.next().expect("calls answers every call");
                if state.is_none() {
                    let response = done(answer(), CARDS.get)?;
                    state = Some(text(&response, "state", CARDS.get)?);
                }
                let response = done(answer(), "ContactCard/query")?;
                let cards = objects(answer(), CARDS.get)?;
                let page_state = text(&response, "queryState", "ContactCard/query")?;
                let total = response["total"].as_u64().ok_or_else(|| {
                    CoreError::Jmap("ContactCard/query omitted its requested total".into())
                })?;
                let ids = strings(&response["ids"]);
                if response["position"].as_u64() != Some(position as u64)
                    || query_state
                        .as_ref()
                        .is_some_and(|known| known != &page_state)
                    || expected_total.is_some_and(|known| known != total)
                    || (ids.is_empty() && (position as u64) < total)
                {
                    continue 'restart;
                }
                query_state.get_or_insert(page_state);
                expected_total.get_or_insert(total);
                listed.extend(ids);
                changed |= self.apply(cards, Vec::new(), None).await?;
                if (listed.len() as u64) < total {
                    continue;
                }
                let listed = listed.into_iter().collect::<HashSet<_>>();
                if listed.len() as u64 != total {
                    continue 'restart;
                }
                let account_id = self.account_id;
                let state = state.take().expect("read with the first page");
                let pruned = self
                    .ctx
                    .db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let mut pruned = false;
                        for card in
                            repo::jmap_contacts::card_ids(&tx, account_id)?.difference(&listed)
                        {
                            pruned |= repo::jmap_contacts::remove_card(&tx, account_id, card)?;
                        }
                        repo::jmap_contacts::set_card_state(&tx, account_id, Some(&state))?;
                        tx.commit()?;
                        Ok(pruned)
                    })
                    .await?;
                return Ok(changed || pruned);
            }
        }
        Err(CoreError::Jmap(
            "ContactCard/query results changed repeatedly while paging; retrying later".into(),
        ))
    }

    /// Stores cards the server sent and removes those it destroyed, and
    /// records `state` with them. A card no address book the user
    /// subscribed to holds is removed too. Returns whether an entry changed.
    async fn apply(
        &self,
        cards: Vec<Value>,
        destroyed: Vec<String>,
        state: Option<String>,
    ) -> Result<bool> {
        let account_id = self.account_id;
        let cards = cards
            .into_iter()
            .filter_map(|card| match card {
                Value::Object(card) => Some(card),
                _ => None,
            })
            .filter_map(|card| {
                let id = card.get("id")?.as_str()?.to_owned();
                let books = card_books(&card);
                let converted = convert(&card);
                if let Err(error) = &converted {
                    tracing::warn!(account_id, card = %id, %error, "JMAP contact card unreadable");
                }
                Some((id, books, Value::Object(card).to_string(), converted))
            })
            .collect::<Vec<_>>();
        self.ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let subscribed = repo::jmap_contacts::subscribed_books(&tx, account_id)?;
                let known = repo::jmap_contacts::known_books(&tx, account_id)?;
                let mut changed = false;
                for id in &destroyed {
                    changed |= repo::jmap_contacts::remove_card(&tx, account_id, id)?;
                }
                for (id, books, card, converted) in &cards {
                    // An address book this device doesn't know yet is new,
                    // and the user's own new ones are subscribed to.
                    let shown = books
                        .iter()
                        .any(|book| subscribed.contains(book) || !known.contains(book));
                    changed |= if shown {
                        repo::jmap_contacts::put_card(
                            &tx,
                            account_id,
                            id,
                            card,
                            books,
                            converted.as_ref().map_err(String::as_str),
                        )?
                    } else {
                        repo::jmap_contacts::remove_card(&tx, account_id, id)?
                    };
                }
                if let Some(state) = &state {
                    repo::jmap_contacts::set_card_state(&tx, account_id, Some(state))?;
                }
                tx.commit()?;
                Ok(changed)
            })
            .await
    }
}

/// Reads the answers to [`Source::change_calls`]: the changes, or `None`
/// when the server can't tell them any more.
fn read_changes(
    kind: &Kind,
    answers: &mut impl Iterator<Item = Answer>,
) -> Result<Option<Changes>> {
    let mut answer = || answers.next().expect("calls answers every call");
    let (changes, created, updated) = (answer(), answer(), answer());
    let changes = match changes {
        Answer::Done(changes) => changes,
        Answer::Failed { kind: error, .. } if error == "cannotCalculateChanges" => {
            return Ok(None);
        }
        answer => return Err(failure(kind.changes, answer)),
    };
    let mut found = objects(created, kind.get)?;
    found.extend(objects(updated, kind.get)?);
    Ok(Some(Changes {
        objects: found,
        destroyed: strings(&changes["destroyed"]),
        state: text(&changes, "newState", kind.changes)?,
        more: changes["hasMoreChanges"].as_bool() == Some(true),
    }))
}

/// The address books a card is in. Cyrus 3.12 names its one address book
/// in `addressBookId`.
fn card_books(card: &Map<String, Value>) -> Vec<String> {
    match (card.get("addressBookIds"), card.get("addressBookId")) {
        (Some(Value::Object(ids)), _) => ids
            .iter()
            .filter(|(_, member)| member.as_bool() == Some(true))
            .map(|(id, _)| id.clone())
            .collect(),
        (_, Some(Value::String(id))) => vec![id.clone()],
        _ => Vec::new(),
    }
}

/// The card as a vCard, or why it can't be one.
fn convert(card: &Map<String, Value>) -> std::result::Result<Card, String> {
    let document =
        crate::jscontact::to_vcard(&local_card(card)).map_err(|error| error.to_string())?;
    Card::parse(document).map_err(|error| error.to_string())
}

/// The card as an entry keeps it: without what only the JMAP account knows,
/// its id and address books (RFC 9610 section 3), and without the pictures
/// the server keeps as blobs, which aren't downloaded.
fn local_card(card: &Map<String, Value>) -> Map<String, Value> {
    let mut card = card.clone();
    for key in ["id", "addressBookIds", "addressBookId"] {
        card.remove(key);
    }
    if let Some(Value::Object(media)) = card.get_mut("media") {
        media.retain(|_, item| match item {
            Value::Object(item) => {
                item.remove("blobId");
                item.contains_key("uri")
            }
            _ => true,
        });
        if media.is_empty() {
            card.remove("media");
        }
    }
    card
}

fn book(value: &Value) -> Option<Book> {
    let rights = &value["myRights"];
    Some(Book {
        remote_id: value["id"].as_str()?.to_owned(),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        sort_order: value["sortOrder"].as_i64().unwrap_or(0),
        is_default: value["isDefault"].as_bool().unwrap_or(false),
        // Older servers don't have subscriptions, and show every book.
        is_subscribed: value["isSubscribed"].as_bool().unwrap_or(true),
        may_write: rights["mayWrite"].as_bool().unwrap_or(false),
    })
}

fn done(answer: Answer, method: &str) -> Result<Value> {
    match answer {
        Answer::Done(response) => Ok(response),
        answer => Err(failure(method, answer)),
    }
}

/// The objects a /get returned.
fn objects(answer: Answer, method: &str) -> Result<Vec<Value>> {
    done(answer, method).map(list)
}

fn list(mut response: Value) -> Vec<Value> {
    match response["list"].take() {
        Value::Array(list) => list,
        _ => Vec::new(),
    }
}

fn failure(method: &str, answer: Answer) -> CoreError {
    match answer {
        Answer::Failed { kind, description } => CoreError::Jmap(match description {
            Some(description) => format!("{method} failed: {kind}: {description}"),
            None => format!("{method} failed: {kind}"),
        }),
        Answer::Done(_) => CoreError::Jmap(format!("{method} answered unexpectedly")),
    }
}

fn text(response: &Value, key: &str, method: &str) -> Result<String> {
    response[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::Jmap(format!("{method} omitted its {key}")))
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}
