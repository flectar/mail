//! Contacts of JMAP accounts (RFC 9610). Their cards are kept as vCards
//! through the RFC 9555 conversion, so the contact layer treats them like
//! the cards of CardDAV address books. A sync reads the account's address
//! books and the cards in those the user subscribed to, with their photos,
//! then uploads the changes made on this device and reads back what the
//! server made of them. A shared mailbox has the contacts of its own
//! account on the server, a team's or another person's.

use super::client::{self, Answer, CORE_CAPABILITY, ConnectedClient};
use super::methods::{
    self, Changes, Kind, SetAnswer, done, list, objects, page_size, read_changes, reason,
    set_answer, set_limits, state_after, strings, text, took,
};
use super::others::{Opened, same_site};
use crate::carddav::vcard::Card;
use crate::db::repo::{
    self,
    jmap_contacts::{Book, ShownBooks, Upload},
};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::jscontact::{self, changes};
use crate::models::{AddressBookChange, JmapAddressBook, JmapAddressBooks, now_ms};
use crate::sync::engine::SyncCtx;
use futures::{StreamExt, TryStreamExt};
use jmap_client::core::session::Capabilities;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CAPABILITY: &str = "urn:ietf:params:jmap:contacts";
const USING: [&str; 2] = [CORE_CAPABILITY, CAPABILITY];
const MAX_LISTING_RESTARTS: usize = 3;
const MAX_CHANGE_PAGES: usize = 10_000;
/// How many times a sync uploads its changes when the server's cards
/// changed since they synced.
const MAX_UPLOADS: usize = 3;
/// The largest photo a contact keeps, as the contact layer shows no larger.
const MAX_PHOTO_BYTES: usize = 1024 * 1024;
const PHOTO_DOWNLOADS: usize = 4;
/// About how many bytes of cards a sync holds before storing them, as
/// photos make them large.
const STORE_BYTES: usize = 4 * 1024 * 1024;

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

/// The session account that holds the contacts of the user, or of the
/// shared mailbox the connection is for, when the server offers them. Cyrus
/// leaves the capability out of an account that has no address book.
pub(crate) fn remote_account(connected: &ConnectedClient) -> Option<String> {
    connected.account_for(CAPABILITY)
}

/// Brings the account's contacts up to date with its server, unless CardDAV
/// syncs them, as the same cards would show twice, or the user turned them
/// off on this device. Mail syncs whatever happens here, so this records
/// its own failures. Returns whether it succeeded.
pub(crate) async fn sync(ctx: &SyncCtx, account_id: i64, connected: &ConnectedClient) -> bool {
    let outcome = sync_contacts(ctx, account_id, connected).await;
    record(ctx, account_id, None, &outcome).await;
    outcome.is_ok()
}

/// Records how a sync went, of the contacts someone shares by `theirs`, or
/// else of the account's own, and tells of what it changed: contacts, or why
/// they don't sync.
async fn record(ctx: &SyncCtx, account_id: i64, theirs: Option<i64>, outcome: &Passed) {
    if let Err(Failed { error, .. }) = outcome {
        tracing::warn!(account_id, theirs, %error, "JMAP contacts failed");
    }
    let (Ok(Pass::Synced { changed } | Pass::Skipped { changed }) | Err(Failed { changed, .. })) =
        outcome;
    let mut changed = *changed;
    // Contacts that don't sync here have no sync to record.
    if !matches!(outcome, Ok(Pass::Skipped { .. })) {
        let error = outcome
            .as_ref()
            .err()
            .map(|failed| failed.error.to_string());
        let recorded = ctx.db.write(move |conn| {
            let id = match theirs {
                Some(id) => id,
                None => match repo::jmap_contacts::of_account(conn, account_id)? {
                    Some(own) => own.id,
                    None => return Ok(false),
                },
            };
            repo::jmap_contacts::finish(conn, id, error.as_deref(), now_ms())
        });
        match recorded.await {
            Ok(news) => changed |= news,
            Err(error) => {
                tracing::warn!(account_id, %error, "JMAP contacts sync unrecorded");
            }
        }
    }
    if changed {
        ctx.bus.emit(CoreEvent::ContactsUpdated { account_id });
    }
}

/// What a pass over contacts came to.
enum Pass {
    /// They synced with the server, which `changed` them or not.
    Synced { changed: bool },
    /// They don't sync here now: the server doesn't offer them, whoever
    /// shared them doesn't any more, CardDAV syncs them, or the user turned
    /// them off on this device. Leaving them to CardDAV, or finding them
    /// gone, may have `changed` them.
    Skipped { changed: bool },
}

/// Why a pass failed, which may have `changed` some contacts first.
struct Failed {
    error: CoreError,
    changed: bool,
}

impl From<CoreError> for Failed {
    fn from(error: CoreError) -> Self {
        Self {
            error,
            changed: false,
        }
    }
}

impl Failed {
    /// Whether the server said so of what it was asked.
    fn is_said(&self) -> bool {
        matches!(self.error, CoreError::Jmap(_) | CoreError::JmapRefused(_))
    }
}

type Passed = std::result::Result<Pass, Failed>;

/// Brings the account's own contacts up to date with its server, unless
/// CardDAV syncs them, as the same cards would show twice, or the user turned
/// them off on this device.
async fn sync_contacts(ctx: &SyncCtx, account_id: i64, c: &ConnectedClient) -> Passed {
    let Some(remote) = remote_account(c) else {
        return not_here(ctx, account_id, c).await;
    };
    if !c.shared {
        return sync_with(ctx, account_id, c, &remote).await;
    }
    // Someone who shares their mail may share no address book, or stop
    // sharing the last one. A sync hears of that from the server, but not
    // one that asked it nothing.
    let offered = ctx
        .db
        .read(move |conn| repo::jmap_contacts::is_offered(conn, account_id))
        .await?;
    if !offered && !shares_books(c, &remote).await? {
        return not_here(ctx, account_id, c).await;
    }
    let outcome = sync_with(ctx, account_id, c, &remote).await;
    let unsure = match &outcome {
        Ok(Pass::Synced { .. }) => false,
        Ok(Pass::Skipped { .. }) => offered,
        Err(failed) => failed.is_said(),
    };
    if unsure && matches!(shares_books(c, &remote).await, Ok(false)) {
        return not_here(ctx, account_id, c).await;
    }
    outcome
}

/// Whether the account `remote`, shared with the user, has address books for
/// them. Stalwart's Session lists contacts for it whatever it shares.
async fn shares_books(c: &ConnectedClient, remote: &str) -> Result<bool> {
    let get = json!({"accountId": remote, "ids": []});
    let answer = c
        .calls(&USING, vec![(BOOKS.get, get)])
        .await
        .map_err(client::map_error)?
        .remove(0);
    match answer {
        Answer::Done(_) => Ok(true),
        answer if answer.settles() => Ok(false),
        answer => Err(methods::failure(BOOKS.get, answer)),
    }
}

/// Records that the server has no contacts for the account. The user's own
/// stay on this device, for when it has them again. Those of a mailbox that
/// someone shares with them go, but for changes that never reached the server
/// (see [`repo::jmap_contacts::forget`]), and so do those shared beside the
/// user's own. What a switch from CardDAV left of them waits while the session
/// is outdated, as [`turn_on_again`] has it wait.
async fn not_here(ctx: &SyncCtx, account_id: i64, c: &ConnectedClient) -> Passed {
    let (shared, name) = (c.shared, c.account_name());
    let outdated = c.session_changed();
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut changed = repo::jmap_contacts::set_available(&tx, account_id, false)?;
            if shared {
                if changed {
                    repo::jmap_contacts::forget(&tx, account_id)?;
                }
                if !outdated {
                    let name = name.as_deref();
                    changed |= repo::jmap_contacts::drop_left_over(&tx, account_id, name)?;
                }
            }
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    Ok(Pass::Skipped { changed })
}

/// Whether CardDAV syncs the contacts that the JMAP server at `base_url`
/// offers the account, which the server calls `name`: its own CardDAV
/// server, or for a shared mailbox, one of the account that opens it, on the
/// same site and with an address book of the mailbox's.
fn carddav_syncs(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    name: Option<String>,
) -> Result<bool> {
    if repo::carddav::get_config(conn, account_id)?.is_some() {
        return Ok(true);
    }
    let config = repo::accounts::get_config(conn, account_id)?
        .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
    let Some(mailbox) = Opened::of(conn, &config, name)? else {
        return Ok(false);
    };
    let on_site = repo::carddav::get_config(conn, mailbox.by)?
        .is_some_and(|carddav| same_site(&carddav.base_url, base_url));
    Ok(on_site
        && repo::carddav::list_addressbooks(conn, Some(mailbox.by))?
            .iter()
            .any(|book| book.enabled && mailbox.has(&book.url)))
}

/// Brings the account's contacts up to date with those of the server's
/// account `remote`.
async fn sync_with(ctx: &SyncCtx, account_id: i64, c: &ConnectedClient, remote: &str) -> Passed {
    // The account's settings show that the server offers contacts also
    // while they don't sync here.
    let (opened, base_url, name) = (remote.to_owned(), c.base_url.clone(), c.account_name());
    let shared = c.shared;
    let (id, came, stopped) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let before = repo::jmap_contacts::of_account(&tx, account_id)?;
            let account = repo::jmap_contacts::open(&tx, account_id, &opened)?;
            if let Some(owner) = name.as_deref().filter(|_| shared) {
                repo::jmap_contacts::set_remote_name(&tx, account.id, owner)?;
            }
            let stopped = if carddav_syncs(&tx, account_id, &base_url, name)? {
                Some(repo::jmap_contacts::give_way(&tx, account_id)?)
            } else {
                (!account.enabled).then_some(false)
            };
            tx.commit()?;
            // They may have been here as someone else's until now.
            let came = before.is_none_or(|before| before.id != account.id);
            Ok((account.id, came, stopped))
        })
        .await?;
    if let Some(changed) = stopped {
        return Ok(Pass::Skipped { changed });
    }
    let source = Source::new(ctx, account_id, c, id, remote, c.shared);
    match source.sync().await {
        Ok(changed) => Ok(Pass::Synced {
            changed: changed || came,
        }),
        Err(failed) => Err(Failed {
            changed: failed.changed || came,
            ..failed
        }),
    }
}

/// The address books of the account's contacts on its server, for the
/// user to manage.
pub(crate) async fn address_books(c: &ConnectedClient) -> Result<JmapAddressBooks> {
    let remote = remote_account(c).ok_or_else(not_offered)?;
    let get = json!({"accountId": remote, "ids": null});
    let answer = c
        .calls(&USING, vec![(BOOKS.get, get)])
        .await
        .map_err(client::map_error)?
        .remove(0);
    Ok(managed_books(c, &remote, objects(answer, BOOKS.get)?))
}

/// Makes `change` to the account's address books on its server, and lists
/// them as they are then. Cards follow at the account's next sync, which
/// sees the change as one made elsewhere: it lists the cards of an address
/// book the user subscribes to again, and drops those that went with one.
pub(crate) async fn change_address_books(
    c: &ConnectedClient,
    change: &AddressBookChange,
) -> Result<JmapAddressBooks> {
    const SET: &str = "AddressBook/set";
    let remote = remote_account(c).ok_or_else(not_offered)?;
    let mut set = Map::new();
    set.insert("accountId".into(), json!(remote));
    // The key the server answers for the change under, and where.
    let (key, answered) = match change {
        AddressBookChange::Create { name } => {
            // Subscribed, as RFC 9610 section 2 has new ones of the user's.
            let book = json!({"name": name, "isSubscribed": true});
            set.insert("create".into(), json!({ "book": book }));
            ("book", "created")
        }
        AddressBookChange::Rename { id, name } => {
            set.insert("update".into(), json!({ id.as_str(): {"name": name} }));
            (id.as_str(), "updated")
        }
        AddressBookChange::Subscribe { id, subscribed } => {
            let patch = json!({"isSubscribed": subscribed});
            set.insert("update".into(), json!({ id.as_str(): patch }));
            (id.as_str(), "updated")
        }
        // Example 4.2: the server sets it after a set that changes nothing,
        // or leaves the default as it was, which the list then shows.
        AddressBookChange::MakeDefault { id } => {
            set.insert("onSuccessSetIsDefault".into(), json!(id));
            ("", "")
        }
        // Its cards that are in no other address book go with it.
        AddressBookChange::Delete { id } => {
            set.insert("destroy".into(), json!([id]));
            set.insert("onDestroyRemoveContents".into(), json!(true));
            (id.as_str(), "destroyed")
        }
    };
    let get = json!({"accountId": remote, "ids": null});
    let mut answers = c
        .calls(&USING, vec![(SET, Value::Object(set)), (BOOKS.get, get)])
        .await
        .map_err(client::map_error)?
        .into_iter();
    let mut answer = || answers.next().expect("calls answers every call");
    let response = done(answer(), SET)?;
    if !answered.is_empty() && !took(&response, answered, key) {
        let error = ["notCreated", "notUpdated", "notDestroyed"]
            .iter()
            .map(|refused| &response[refused][key])
            .find(|error| !error.is_null())
            .unwrap_or(&Value::Null);
        // Cyrus keeps the user subscribed to their own address books.
        let kept = matches!(
            change,
            AddressBookChange::Subscribe {
                subscribed: false,
                ..
            }
        ) && error["type"] == "invalidProperties"
            && strings(&error["properties"]) == ["isSubscribed"];
        if kept {
            return Err(CoreError::Jmap("the server always keeps it synced".into()));
        }
        return Err(CoreError::Jmap(reason(error)));
    }
    Ok(managed_books(c, &remote, objects(answer(), BOOKS.get)?))
}

fn not_offered() -> CoreError {
    CoreError::NotFound("the server no longer offers contacts".into())
}

fn no_longer_kept() -> CoreError {
    CoreError::NotFound("contacts are no longer kept on this device".into())
}

/// Address books as the user manages them, in the order RFC 9610 section 2
/// gives: by `sortOrder`, then by name.
fn managed_books(c: &ConnectedClient, remote: &str, listed: Vec<Value>) -> JmapAddressBooks {
    let mut books = listed
        .iter()
        .filter_map(|value| {
            let book = book(value)?;
            // Those of a shared mailbox are whoever's it is, too.
            let shared = c.shared
                || value["shareWith"]
                    .as_object()
                    .is_some_and(|principals| !principals.is_empty());
            Some((
                book.sort_order,
                JmapAddressBook {
                    id: book.remote_id,
                    name: book.name,
                    is_default: book.is_default,
                    is_subscribed: book.is_subscribed,
                    may_write: book.may_write,
                    may_delete: value["myRights"]["mayDelete"].as_bool().unwrap_or(false),
                    shared,
                },
            ))
        })
        .collect::<Vec<_>>();
    books.sort_by_cached_key(|(order, book)| (*order, book.name.to_lowercase(), book.id.clone()));
    let may_create = may_create_books(c, remote);
    JmapAddressBooks {
        may_create,
        // A server without `isDefault` doesn't know `onSuccessSetIsDefault`
        // either, and refuses a set with it. The default of a shared mailbox
        // is a team's to choose, whose members may create address books
        // there too, and another person's alone.
        has_default: (!c.shared || may_create)
            && listed.iter().any(|value| value["isDefault"].is_boolean()),
        books: books.into_iter().map(|(_, book)| book).collect(),
    }
}

/// Whether the user may create address books in the server's account
/// `remote` (RFC 9610 section 1.4.1).
fn may_create_books(c: &ConnectedClient, remote: &str) -> bool {
    let session = c.client.session();
    match session
        .account(remote)
        .and_then(|account| account.capability(CAPABILITY))
    {
        Some(Capabilities::Other(capability)) => capability["mayCreateAddressBook"]
            .as_bool()
            .unwrap_or(false),
        _ => false,
    }
}

/// Whether the server's account `remote` is from before RFC 9610, as its
/// capability then lacks `maxAddressBooksPerCard` (section 1.4.1). Cyrus
/// 3.12 is, and names the one address book of a card in `addressBookId`.
fn before_rfc_9610(c: &ConnectedClient, remote: &str) -> bool {
    let session = c.client.session();
    match session
        .account(remote)
        .and_then(|account| account.capability(CAPABILITY))
    {
        Some(Capabilities::Other(capability)) => capability.get("maxAddressBooksPerCard").is_none(),
        _ => false,
    }
}

/// What uploading changes came to.
enum Pushed {
    /// No change was ready.
    Nothing,
    /// Changes went up: the server took some when `taken`, and how others
    /// went `changed` the contacts.
    Sent { taken: bool, changed: bool },
    /// The server's cards changed since they synced, so the changes that
    /// were to go next didn't.
    Outdated,
}

/// A change going up in a ContactCard/set call.
struct Sending {
    upload: Upload,
    kind: SendKind,
}

enum SendKind {
    /// A new card, without its id.
    Create(Map<String, Value>),
    /// A patch of the card the change goes to.
    Update {
        base: Map<String, Value>,
        patch: Map<String, Value>,
    },
    Destroy,
}

/// What became of a change, to record.
enum Outcome {
    Uploaded {
        id: i64,
        revision: i64,
        remote_id: String,
        card: Map<String, Value>,
    },
    Destroyed(i64),
    /// The server no longer has the card the change goes to.
    Gone(String),
    Refused(i64, String),
}

/// Contacts in one account on the server, `remote`: the user's own or those
/// that someone shares with them, by their [`ContactAccount::id`].
struct Source<'a> {
    ctx: &'a SyncCtx,
    account_id: i64,
    c: &'a ConnectedClient,
    id: i64,
    remote: &'a str,
    /// Whether the account is someone else's, who may share only some of its
    /// address books, as a shared mailbox's is too.
    shared: bool,
    page: usize,
    /// Whether contacts here changed so far.
    changed: AtomicBool,
}

impl<'a> Source<'a> {
    fn new(
        ctx: &'a SyncCtx,
        account_id: i64,
        c: &'a ConnectedClient,
        id: i64,
        remote: &'a str,
        shared: bool,
    ) -> Self {
        Self {
            ctx,
            account_id,
            c,
            id,
            remote,
            shared,
            page: page_size(c),
            changed: AtomicBool::new(false),
        }
    }

    async fn calls(&self, calls: Vec<(&str, Value)>) -> Result<Vec<Answer>> {
        self.c.calls(&USING, calls).await.map_err(client::map_error)
    }

    /// Makes `change` to what this device has of them, all or nothing, while
    /// it keeps them for the account: someone else's may go as they sync.
    async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (id, account_id) = (self.id, self.account_id);
        self.ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let kept = repo::jmap_contacts::get(&tx, id)?;
                if kept.is_none_or(|kept| kept.account_id != account_id) {
                    return Err(no_longer_kept());
                }
                let result = change(&tx)?;
                tx.commit()?;
                Ok(result)
            })
            .await
    }

    /// As [`Self::write`], for a `change` that tells whether contacts
    /// changed.
    async fn change(
        &self,
        change: impl FnOnce(&Connection) -> Result<bool> + Send + 'static,
    ) -> Result<bool> {
        let changed = self.write(change).await?;
        self.changed.fetch_or(changed, Ordering::Relaxed);
        Ok(changed)
    }

    /// Brings them up to date with the server, and uploads the changes made
    /// here. Returns whether contacts changed.
    async fn sync(&self) -> std::result::Result<bool, Failed> {
        self.exchange().await.map_err(|error| Failed {
            error,
            changed: self.changed.load(Ordering::Relaxed),
        })
    }

    async fn exchange(&self) -> Result<bool> {
        let mut changed = self.pull().await?;
        let mut tried = HashSet::new();
        for _ in 0..MAX_UPLOADS {
            match self.push(&mut tried).await? {
                Pushed::Nothing => return Ok(changed),
                Pushed::Sent {
                    taken,
                    changed: recorded,
                } => {
                    // The server may have stored the changes differently.
                    if taken {
                        self.pull().await?;
                    }
                    return Ok(changed || taken || recorded);
                }
                // Changes that went up before are read back with the others.
                Pushed::Outdated => {
                    self.pull().await?;
                    changed = true;
                }
            }
        }
        Err(CoreError::Jmap(
            "ContactCard/set kept finding the cards changed; retrying later".into(),
        ))
    }

    /// Brings the address books and cards up to date with the server.
    /// Returns whether contacts changed.
    async fn pull(&self) -> Result<bool> {
        let (id, account_id) = (self.id, self.account_id);
        let (states, left) = self
            .ctx
            .db
            .read(move |conn| {
                let theirs = repo::jmap_contacts::get(conn, id)?.ok_or_else(no_longer_kept)?;
                let owner = theirs.remote_name.as_deref();
                let left = repo::jmap_contacts::left_over(conn, account_id, owner)?;
                Ok((theirs.book_state.zip(theirs.card_state), left))
            })
            .await?;
        let Some((book_state, card_state)) = states.filter(|_| left.is_empty()) else {
            // The first sync, one after a listing that didn't finish, or one
            // that may have something left over lists everything.
            let (changed, _) = self.store_books(self.list_books().await?, true).await?;
            return Ok(self.list_cards(left).await? || changed);
        };
        // One request asks for the changes of both.
        let mut calls = self.change_calls(&BOOKS, &book_state, 0);
        calls.extend(self.change_calls(&CARDS, &card_state, 3));
        let mut answers = self.calls(calls).await?.into_iter();
        let books = read_changes(&BOOKS, &mut answers)?;
        let cards = read_changes(&CARDS, &mut answers)?;
        let (mut changed, widened) = match books {
            Some(books) if !books.more => self.store_books(books, false).await?,
            // Address books are few, so any doubt lists them again.
            _ => self.store_books(self.list_books().await?, true).await?,
        };
        changed |= match cards {
            // No change of cards tells of those of an address book that
            // came here with them (see `store_books`).
            Some(cards) if !widened => match self.follow_cards(card_state, cards).await? {
                Some(changed) => changed,
                None => self.list_cards(left).await?,
            },
            _ => self.list_cards(left).await?,
        };
        Ok(changed)
    }

    /// Uploads the changes made on this device in ContactCard/set calls of
    /// as many as the server takes at once. One that changes cards the
    /// server has takes only while they are in the state they synced to
    /// (RFC 8620 section 5.3). A change it refused goes again next time;
    /// `tried` holds those this sync sent already.
    async fn push(&self, tried: &mut HashSet<i64>) -> Result<Pushed> {
        let id = self.id;
        let state = self
            .ctx
            .db
            .read(move |conn| repo::jmap_contacts::get(conn, id))
            .await?
            .and_then(|contacts| contacts.card_state);
        let Some(state) = state else {
            return Ok(Pushed::Nothing);
        };
        let mut state = Some(state);
        let (limit, budget) = set_limits(self.c);
        let before_rfc = before_rfc_9610(self.c, self.remote);
        let shared = self.shared;
        let settled = self
            .change(move |tx| repo::jmap_contacts::settle_refused(tx, id, shared))
            .await?;
        let mut pushed = if settled {
            Pushed::Sent {
                taken: false,
                changed: true,
            }
        } else {
            Pushed::Nothing
        };
        loop {
            let skipped = tried.iter().copied().collect::<Vec<_>>();
            let (uploads, one_book) = self
                .write(move |tx| {
                    let mut uploads = Vec::new();
                    for upload in
                        repo::jmap_contacts::pending_uploads(tx, id, &skipped, limit, budget)?
                    {
                        let book = match upload.remote_id {
                            Some(_) => None,
                            None => repo::jmap_contacts::creation_book(tx, id, upload.id)?,
                        };
                        uploads.push((upload, book));
                    }
                    // Its cards show how the server names their address
                    // book, and its capability tells before it has any.
                    let one_book =
                        repo::jmap_contacts::names_one_book(tx, id)?.unwrap_or(before_rfc);
                    Ok((uploads, one_book))
                })
                .await?;
            if uploads.is_empty() {
                return Ok(pushed);
            }
            let mut outcomes = Vec::new();
            let mut sending = Vec::new();
            for (upload, book) in uploads {
                tried.insert(upload.id);
                // A new contact waits for an address book to take it.
                if upload.remote_id.is_none() && book.is_none() {
                    continue;
                }
                match sending_kind(&upload, book.as_deref(), one_book) {
                    Ok(Some(kind)) => sending.push(Sending { upload, kind }),
                    // The change reads as the card the server has.
                    Ok(None) => outcomes.push(Outcome::Uploaded {
                        id: upload.id,
                        revision: upload.revision,
                        remote_id: upload.remote_id.clone().unwrap_or_default(),
                        card: upload
                            .card
                            .as_deref()
                            .and_then(|card| serde_json::from_str(card).ok())
                            .unwrap_or_default(),
                    }),
                    Err(error) => outcomes.push(Outcome::Refused(upload.id, error)),
                }
            }
            let mut taken = false;
            let mut duplicates = Vec::new();
            // Last first, to take them from the end in order.
            let mut rest = sending;
            rest.reverse();
            // Once the server turned a call down whole, each change goes
            // alone, so that one it can't take holds up no other.
            let mut alone = false;
            // New cards that go again without members the server refused,
            // which they do once.
            let mut adapted = HashSet::new();
            while !rest.is_empty() {
                let call = if alone {
                    rest.pop().into_iter().collect::<Vec<_>>()
                } else {
                    rest.drain(..).rev().collect()
                };
                // New cards can't overwrite anything, so only changes of the
                // server's cards wait for the state they synced to.
                let guarded = call
                    .iter()
                    .any(|sending| !matches!(sending.kind, SendKind::Create(_)));
                let answer = match (guarded, &state) {
                    (true, None) => Ok(SetAnswer::Outdated),
                    (true, Some(held)) => self.set(&call, Some(held.as_str())).await,
                    (false, _) => self.set(&call, None).await,
                };
                let answer = match answer {
                    Ok(SetAnswer::Done(answer)) => answer,
                    Ok(SetAnswer::Outdated) => {
                        // What of this call went up comes back with the
                        // next pull, and the rest goes again over the cards
                        // as it brings them.
                        for sending in call.iter().chain(&rest) {
                            tried.remove(&sending.upload.id);
                        }
                        self.record(outcomes).await?;
                        return Ok(Pushed::Outdated);
                    }
                    Ok(SetAnswer::Refused { reason, split }) => {
                        if split && call.len() > 1 {
                            alone = true;
                            rest.extend(call.into_iter().rev());
                        } else {
                            outcomes.extend(call.iter().map(|sending| {
                                Outcome::Refused(sending.upload.id, reason.clone())
                            }));
                        }
                        continue;
                    }
                    Err(error) => {
                        // What the server took before stays recorded.
                        self.record(outcomes).await?;
                        return Err(error);
                    }
                };
                state = state_after(&answer, state.as_deref(), guarded);
                let mut again = Vec::new();
                for sending in call {
                    match result(&answer, &sending) {
                        Ok(server) => {
                            taken = true;
                            outcomes.push(taken_outcome(sending, server));
                        }
                        Err(error) => match retry(&sending, &error) {
                            // Creations a server refused for members it
                            // doesn't take, such as Cyrus for version 2.0,
                            // go next without them.
                            Retry::Adapted(kind) if adapted.insert(sending.upload.id) => {
                                again.push(Sending {
                                    upload: sending.upload,
                                    kind,
                                });
                            }
                            Retry::Duplicate => duplicates.push((sending, error)),
                            _ => outcomes.push(refusal(&sending, &error)),
                        },
                    }
                }
                rest.extend(again.into_iter().rev());
            }
            let mut changed = self.record(outcomes).await?;
            if !duplicates.is_empty() {
                changed |= self.link_duplicates(duplicates).await?;
            }
            pushed = match pushed {
                Pushed::Sent {
                    taken: before,
                    changed: was,
                } => Pushed::Sent {
                    taken: before || taken,
                    changed: was || changed,
                },
                _ => Pushed::Sent { taken, changed },
            };
        }
    }

    /// Sends a ContactCard/set call of `sending`, in `state` when given.
    async fn set(&self, sending: &[Sending], state: Option<&str>) -> Result<SetAnswer> {
        let mut create = Map::new();
        let mut update = Map::new();
        let mut destroy = Vec::new();
        for sending in sending {
            match &sending.kind {
                SendKind::Create(card) => {
                    create.insert(creation_id(&sending.upload), Value::Object(card.clone()));
                }
                SendKind::Update { patch, .. } => {
                    update.insert(remote_id(&sending.upload), Value::Object(patch.clone()));
                }
                SendKind::Destroy => destroy.push(Value::String(remote_id(&sending.upload))),
            }
        }
        let mut arguments = json!({"accountId": self.remote});
        if let Some(state) = state {
            arguments["ifInState"] = state.into();
        }
        for (key, value) in [
            ("create", Value::Object(create)),
            ("update", Value::Object(update)),
            ("destroy", Value::Array(destroy)),
        ] {
            if value.as_object().is_some_and(|map| !map.is_empty())
                || value.as_array().is_some_and(|list| !list.is_empty())
            {
                arguments[key] = value;
            }
        }
        let answer = self
            .calls(vec![("ContactCard/set", arguments)])
            .await?
            .remove(0);
        set_answer("ContactCard/set", answer)
    }

    /// Links new contacts to the cards the server already has with their
    /// UIDs, as when the answer to an earlier creation got lost. Returns
    /// whether that changed the contacts.
    async fn link_duplicates(&self, duplicates: Vec<(Sending, Value)>) -> Result<bool> {
        let mut changed = false;
        for chunk in duplicates.chunks(self.page) {
            let conditions = chunk
                .iter()
                .filter_map(|(sending, _)| match &sending.kind {
                    SendKind::Create(card) => Some(json!({"uid": card.get("uid")?})),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let calls = vec![
                (
                    "ContactCard/query",
                    json!({
                        "accountId": self.remote,
                        "filter": {"operator": "OR", "conditions": conditions},
                    }),
                ),
                (
                    CARDS.get,
                    json!({
                        "accountId": self.remote,
                        "#ids": {"resultOf": "c0", "name": "ContactCard/query", "path": "/ids"},
                    }),
                ),
            ];
            // A server that can't look UIDs up leaves the new contacts
            // refused.
            let found = match self.calls(calls).await?.pop() {
                Some(Answer::Done(response)) => list(response),
                _ => Vec::new(),
            };
            changed |= self.apply(found, Vec::new(), None).await?;
        }
        // One the server keeps where the user doesn't see it stays apart.
        let outcomes = duplicates
            .iter()
            .map(|(sending, error)| refusal(sending, error))
            .collect::<Vec<_>>();
        let contacts = self.id;
        let refused = self
            .change(move |tx| {
                let mut refused = false;
                for outcome in outcomes {
                    if let Outcome::Refused(id, reason) = outcome
                        && repo::jmap_contacts::is_new(tx, contacts, id)?
                    {
                        refused |= repo::jmap_contacts::refused(tx, id, &reason)?;
                    }
                }
                Ok(refused)
            })
            .await?;
        Ok(changed || refused)
    }

    /// Records what became of changes. Returns whether that changed the
    /// contacts.
    async fn record(&self, outcomes: Vec<Outcome>) -> Result<bool> {
        if outcomes.is_empty() {
            return Ok(false);
        }
        let contacts = self.id;
        self.change(move |tx| {
            let mut changed = false;
            for outcome in outcomes {
                changed |= match outcome {
                    Outcome::Uploaded {
                        id,
                        revision,
                        remote_id,
                        card,
                    } => {
                        repo::jmap_contacts::uploaded(
                            tx,
                            id,
                            revision,
                            &remote_id,
                            &Value::Object(card).to_string(),
                        )?;
                        true
                    }
                    Outcome::Destroyed(id) => {
                        repo::jmap_contacts::destroyed(tx, id)?;
                        true
                    }
                    Outcome::Gone(remote_id) => {
                        repo::jmap_contacts::remove_card(tx, contacts, &remote_id)?
                    }
                    Outcome::Refused(id, reason) => repo::jmap_contacts::refused(tx, id, &reason)?,
                };
            }
            Ok(changed)
        })
        .await
    }

    /// A /changes call of `kind` since `since` and gets of what it created
    /// and updated, to go at position `first` of a request.
    fn change_calls(&self, kind: &Kind, since: &str, first: usize) -> Vec<(&'static str, Value)> {
        methods::change_calls(kind, self.remote, self.page, since, first)
    }

    /// Every address book of the account, as changes that leave none out.
    async fn list_books(&self) -> Result<Changes> {
        let get = json!({"accountId": self.remote, "ids": null, "properties": BOOKS.properties});
        let answer = self.calls(vec![(BOOKS.get, get)]).await?.remove(0);
        let response = done(answer, BOOKS.get)?;
        Ok(Changes {
            state: text(&response, "state", BOOKS.get)?,
            objects: list(response),
            created: HashSet::new(),
            destroyed: Vec::new(),
            more: false,
        })
    }

    /// Stores changed address books, or with `listed`, every one there is.
    /// Returns whether contacts changed, and whether an address book came
    /// here with cards that no change of cards tells of: any but one just
    /// created, such as one the user subscribed to again, or one shared with
    /// them.
    async fn store_books(&self, books: Changes, listed: bool) -> Result<(bool, bool)> {
        let Changes {
            objects,
            created,
            destroyed,
            state,
            ..
        } = books;
        let books = objects.iter().filter_map(book).collect::<Vec<_>>();
        let id = self.id;
        let stored = self.write(move |tx| {
            let put = repo::jmap_contacts::put_books(tx, id, &books)?;
            let removed = if listed {
                let ids = books
                    .iter()
                    .map(|book| book.remote_id.clone())
                    .collect::<Vec<_>>();
                repo::jmap_contacts::remove_books(tx, id, &ids, true)?
            } else {
                repo::jmap_contacts::remove_books(tx, id, &destroyed, false)?
            };
            repo::jmap_contacts::relink_cards(tx, id)?;
            let hidden = repo::jmap_contacts::remove_unsubscribed(tx, id)?;
            repo::jmap_contacts::set_book_state(tx, id, &state)?;
            // A listing finds those cards, and until one finishes, the
            // syncs after list them again.
            let widened = !put.arrived.is_subset(&created);
            if widened {
                repo::jmap_contacts::set_card_state(tx, id, None)?;
            }
            Ok((put.changed || removed || hidden, widened))
        });
        let (changed, widened) = stored.await?;
        self.changed.fetch_or(changed, Ordering::Relaxed);
        Ok((changed, widened))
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
                ..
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
    /// underneath, and removes those the server no longer has. So goes what
    /// none of them took over of the address books `left`, which were left
    /// over when it began (see [`repo::jmap_contacts::left_over`]). The state
    /// is read first, so changes made while paging come next time.
    async fn list_cards(&self, left: Vec<String>) -> Result<bool> {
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
                let (id, shared) = (self.id, self.shared);
                let state = state.take().expect("read with the first page");
                let pruned = self
                    .change(move |tx| {
                        let mut pruned = repo::jmap_contacts::settle_refused(tx, id, shared)?;
                        for url in &left {
                            pruned |= repo::jmap_contacts::drop_kept_from(tx, url)?;
                        }
                        for card in repo::jmap_contacts::card_ids(tx, id)?.difference(&listed) {
                            pruned |= repo::jmap_contacts::remove_card(tx, id, card)?;
                        }
                        repo::jmap_contacts::set_card_state(tx, id, Some(&state))?;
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

    /// Stores cards the server sent with their photos and removes those it
    /// destroyed, and records `state` with them. A card no address book the
    /// user subscribed to holds is removed too, unless a change of it waits
    /// to upload. Cards are stored a few at a time, as photos make them
    /// large, and storing one again changes nothing. Returns whether an
    /// entry changed.
    async fn apply(
        &self,
        cards: Vec<Value>,
        destroyed: Vec<String>,
        state: Option<String>,
    ) -> Result<bool> {
        let mut converted =
            futures::stream::iter(cards.into_iter().filter_map(|card| match card {
                Value::Object(card) => Some(card),
                _ => None,
            }))
            .map(|card| self.prepare(card))
            .buffered(PHOTO_DOWNLOADS);
        let mut changed = false;
        let mut destroyed = Some(destroyed);
        let mut batch = Vec::new();
        let mut size = 0;
        while let Some(card) = converted.try_next().await? {
            let Some(card) = card else {
                continue;
            };
            size += card.size();
            batch.push(card);
            if size >= STORE_BYTES {
                let destroyed = destroyed.take().unwrap_or_default();
                changed |= self
                    .store(std::mem::take(&mut batch), destroyed, None)
                    .await?;
                size = 0;
            }
        }
        let destroyed = destroyed.take().unwrap_or_default();
        Ok(self.store(batch, destroyed, state).await? || changed)
    }

    /// A card the server sent as a vCard, with its photo when the server
    /// keeps one as a blob. `None` when the card has no id.
    async fn prepare(&self, card: Map<String, Value>) -> Result<Option<Prepared>> {
        let account_id = self.account_id;
        let Some(id) = card.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return Ok(None);
        };
        let books = card_books(&card);
        let photo = match photo_blob(&card) {
            Some(blob) => self.photo(&id, &books, blob).await?,
            None => None,
        };
        let converted = convert(&card, photo.as_ref());
        if let Err(error) = &converted {
            tracing::warn!(account_id, card = %id, %error, "JMAP contact card unreadable");
        }
        Ok(Some(Prepared {
            books,
            card: Value::Object(card).to_string(),
            id,
            converted,
        }))
    }

    /// The photo of card `id`, which is in `books`, as data, from the version
    /// this device keeps when it has the same blob, or else downloaded.
    /// `None` when the card doesn't show here, the server no longer has the
    /// photo, or it's too large to keep.
    async fn photo(
        &self,
        id: &str,
        books: &[String],
        blob: PhotoBlob<'_>,
    ) -> Result<Option<Photo>> {
        let (contacts, shared) = (self.id, self.shared);
        let (remote_id, books) = (id.to_owned(), books.to_owned());
        let versions = self
            .ctx
            .db
            .read(move |conn| {
                let shown = ShownBooks::of(conn, contacts, shared)?.show(&books)
                    || repo::jmap_contacts::has_change(conn, contacts, &remote_id)?;
                shown
                    .then(|| repo::jmap_contacts::shown_versions(conn, contacts, &remote_id))
                    .transpose()
            })
            .await?;
        let Some(versions) = versions else {
            return Ok(None);
        };
        let kept = versions.iter().find_map(|(card, document)| {
            let card = serde_json::from_str::<Value>(card).ok()?;
            (card["media"][blob.key]["blobId"].as_str() == Some(blob.id))
                .then(|| changes::media(document))?
                .get(blob.key)?
                .get("uri")?
                .as_str()
                .filter(|uri| uri.starts_with("data:"))
                .map(str::to_owned)
        });
        if let Some(uri) = kept {
            return Ok(Some(Photo {
                key: blob.key.to_owned(),
                uri,
            }));
        }
        let url = self
            .c
            .blob_url_in(self.remote, blob.id, "photo", blob.media_type);
        Ok(download_photo(self.c, url).await?.map(|bytes| {
            use base64::Engine;
            Photo {
                key: blob.key.to_owned(),
                uri: format!(
                    "data:{};base64,{}",
                    blob.media_type,
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ),
            }
        }))
    }

    /// Stores prepared cards and removes those the server destroyed, and
    /// records `state` with them. Returns whether an entry changed.
    async fn store(
        &self,
        cards: Vec<Prepared>,
        destroyed: Vec<String>,
        state: Option<String>,
    ) -> Result<bool> {
        if cards.is_empty() && destroyed.is_empty() && state.is_none() {
            return Ok(false);
        }
        let (contacts, shared) = (self.id, self.shared);
        self.change(move |tx| {
            let here = ShownBooks::of(tx, contacts, shared)?;
            let mut changed = false;
            for id in &destroyed {
                changed |= repo::jmap_contacts::remove_card(tx, contacts, id)?;
            }
            for Prepared {
                id,
                books,
                card,
                converted,
            } in &cards
            {
                // A change still goes to a card the user doesn't see.
                let shown = here.show(books) || repo::jmap_contacts::has_change(tx, contacts, id)?;
                changed |= if shown {
                    repo::jmap_contacts::put_card(
                        tx,
                        contacts,
                        id,
                        card,
                        books,
                        converted.as_ref().map_err(String::as_str),
                    )?
                } else {
                    repo::jmap_contacts::remove_card(tx, contacts, id)?
                };
            }
            if let Some(state) = &state {
                repo::jmap_contacts::set_card_state(tx, contacts, Some(state))?;
            }
            Ok(changed)
        })
        .await
    }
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

/// A card the server sent, ready to store.
struct Prepared {
    id: String,
    books: Vec<String>,
    /// Its JSON.
    card: String,
    /// It as a vCard, or why it can't be one.
    converted: std::result::Result<Card, String>,
}

impl Prepared {
    /// About how many bytes it holds.
    fn size(&self) -> usize {
        self.card.len()
            + self
                .converted
                .as_ref()
                .map_or(0, |card| card.document().len())
    }
}

/// A photo the server keeps as a blob (RFC 9610 section 3).
#[derive(Clone, Copy)]
struct PhotoBlob<'a> {
    /// Its key in the card's media.
    key: &'a str,
    id: &'a str,
    media_type: &'a str,
}

/// A photo as data, by its key in the card's media.
struct Photo {
    key: String,
    uri: String,
}

/// The photo of the card that the server keeps as a blob, the preferred
/// one when it has several (RFC 9553 section 1.5.4).
fn photo_blob(card: &Map<String, Value>) -> Option<PhotoBlob<'_>> {
    card.get("media")?
        .as_object()?
        .iter()
        .filter_map(|(key, item)| {
            let media_type = item.get("mediaType")?.as_str()?;
            (item.get("kind")?.as_str()? == "photo"
                && media_type.to_ascii_lowercase().starts_with("image/"))
            .then_some(())?;
            let pref = item.get("pref").and_then(Value::as_u64).unwrap_or(u64::MAX);
            Some((
                pref,
                PhotoBlob {
                    key,
                    id: item.get("blobId")?.as_str()?,
                    media_type,
                },
            ))
        })
        .min_by_key(|(pref, _)| *pref)
        .map(|(_, blob)| blob)
}

/// Downloads a photo. `None` when the server no longer has it, or it's too
/// large to keep.
async fn download_photo(c: &ConnectedClient, url: String) -> Result<Option<Vec<u8>>> {
    let failed = |error: reqwest::Error| {
        CoreError::Network(format!(
            "JMAP contact photo download failed: {}",
            client::transport_failure(error)
        ))
    };
    let response = c.get(url).send().await.map_err(failed)?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(CoreError::Auth(
            "JMAP rejected credentials while downloading a contact photo".into(),
        ));
    }
    if matches!(status.as_u16(), 403 | 404 | 410) {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(CoreError::Jmap(format!(
            "JMAP contact photo download returned HTTP {status}"
        )));
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_PHOTO_BYTES as u64)
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(failed)?;
        if bytes.len() + chunk.len() > MAX_PHOTO_BYTES {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// The card as a vCard, or why it can't be one. A photo that makes it too
/// large stays out.
fn convert(card: &Map<String, Value>, photo: Option<&Photo>) -> std::result::Result<Card, String> {
    let read = |photo| {
        let document =
            jscontact::to_vcard(&local_card(card, photo)).map_err(|error| error.to_string())?;
        Card::parse(document).map_err(|error| error.to_string())
    };
    match read(photo) {
        Err(_) if photo.is_some() => read(None),
        converted => converted,
    }
}

/// The card as an entry keeps it: without what only the JMAP account knows,
/// its id and address books (RFC 9610 section 3), and with `photo` as data
/// in place of its blob. Other media the server keeps as blobs stay out.
fn local_card(card: &Map<String, Value>, photo: Option<&Photo>) -> Map<String, Value> {
    let mut card = card.clone();
    for key in changes::ACCOUNT_MEMBERS {
        card.remove(key);
    }
    if let Some(Value::Object(media)) = card.get_mut("media") {
        media.retain(|key, item| match item {
            Value::Object(item) => {
                item.remove("blobId");
                if let Some(photo) = photo.filter(|photo| &photo.key == key) {
                    item.insert("uri".into(), photo.uri.clone().into());
                }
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

/// How a change goes up, or `None` when it changes nothing the server's
/// card holds, or why it can't. A new card names its address book as the
/// server reads it: Cyrus 3.12 in `addressBookId`, with version 1.0.
fn sending_kind(
    upload: &Upload,
    book: Option<&str>,
    one_book: bool,
) -> std::result::Result<Option<SendKind>, String> {
    if upload.deleted {
        return Ok(Some(SendKind::Destroy));
    }
    let Some(base) = upload.card.as_deref() else {
        let mut card = changes::creation(&upload.document).map_err(|error| error.to_string())?;
        if let Some(book) = book {
            card.insert("addressBookIds".into(), json!({ book: true }));
        }
        if one_book {
            to_one_book(&mut card);
        }
        return Ok(Some(SendKind::Create(card)));
    };
    let base: Map<String, Value> = serde_json::from_str(base).map_err(|error| error.to_string())?;
    let patch = changes::edits(&base, &upload.document).map_err(|error| error.to_string())?;
    Ok((!patch.is_empty()).then_some(SendKind::Update { base, patch }))
}

/// Names a new card's address book as Cyrus 3.12 reads it.
fn to_one_book(card: &mut Map<String, Value>) {
    if let Some(Value::Object(books)) = card.remove("addressBookIds")
        && let Some(book) = books.keys().next()
    {
        card.insert("addressBookId".into(), book.clone().into());
    }
    card.insert("version".into(), "1.0".into());
}

fn creation_id(upload: &Upload) -> String {
    format!("n{}", upload.id)
}

fn remote_id(upload: &Upload) -> String {
    upload.remote_id.clone().unwrap_or_default()
}

/// The result of a change in the answer to a ContactCard/set call: what
/// the server set beyond the change, or its SetError, null when the answer
/// leaves the change out.
fn result(response: &Value, sending: &Sending) -> std::result::Result<Value, Value> {
    let (done, failed, key) = match &sending.kind {
        SendKind::Create(_) => ("created", "notCreated", creation_id(&sending.upload)),
        SendKind::Update { .. } => ("updated", "notUpdated", remote_id(&sending.upload)),
        SendKind::Destroy => ("destroyed", "notDestroyed", remote_id(&sending.upload)),
    };
    if let Some(error) = response[failed].get(&key) {
        return Err(error.clone());
    }
    match &response[done] {
        Value::Object(done) => done.get(&key).cloned().ok_or(Value::Null),
        Value::Array(done) if done.iter().any(|id| id.as_str() == Some(key.as_str())) => {
            Ok(Value::Null)
        }
        _ => Err(Value::Null),
    }
}

/// What a change the server took makes of its card. A new card is what
/// went up with what the server set (RFC 8620 section 5.3), and so is a
/// patched one. Reading back what the server stored follows.
fn taken_outcome(sending: Sending, server: Value) -> Outcome {
    let Sending { upload, kind } = sending;
    let set = match server {
        Value::Object(set) => set,
        _ => Map::new(),
    };
    let (remote_id, mut card) = match kind {
        SendKind::Destroy => return Outcome::Destroyed(upload.id),
        SendKind::Create(card) => {
            let id = set.get("id").and_then(Value::as_str).map(str::to_owned);
            match id {
                Some(id) => (id, card),
                // Without its id the card can't be told apart; it comes in
                // with the next changes and links by its UID.
                None => {
                    return Outcome::Refused(
                        upload.id,
                        "the server created the contact without telling its id".into(),
                    );
                }
            }
        }
        SendKind::Update { mut base, patch } => {
            changes::apply(&mut base, &patch);
            (remote_id(&upload), base)
        }
    };
    card.extend(set);
    Outcome::Uploaded {
        id: upload.id,
        revision: upload.revision,
        remote_id,
        card,
    }
}

/// What to do about a change the server refused with SetError `error`.
enum Retry {
    /// Send it again so.
    Adapted(SendKind),
    /// A new card has a UID that a card of the server has already.
    Duplicate,
    No,
}

/// Whether a refused change goes again. A server may refuse a new card for
/// a UID it has already (RFC 9610 section 3), or for members it doesn't
/// take: Cyrus version 2.0 (RFC 9982 section 3), as it has version 1.0
/// of RFC 9553 only, and Stalwart the vCard conversion members at the top
/// (RFC 9555 section 2.15), which then stay out.
fn retry(sending: &Sending, error: &Value) -> Retry {
    let SendKind::Create(card) = &sending.kind else {
        return Retry::No;
    };
    if error["type"] != "invalidProperties" {
        return Retry::No;
    }
    let properties = strings(&error["properties"]);
    if properties.iter().any(|property| property == "uid") {
        return Retry::Duplicate;
    }
    let adaptable = |property: &String| property == "version" || property.starts_with("vCard");
    if properties.is_empty() || !properties.iter().all(adaptable) {
        return Retry::No;
    }
    let mut card = card.clone();
    for property in &properties {
        if property == "version" {
            card.insert("version".into(), "1.0".into());
        } else {
            card.remove(property);
        }
    }
    Retry::Adapted(SendKind::Create(card))
}

/// What became of a change the server refused.
fn refusal(sending: &Sending, error: &Value) -> Outcome {
    let reason = reason(error);
    match (&sending.kind, error["type"].as_str()) {
        // The server deleted the card the change goes to.
        (SendKind::Update { .. }, Some("notFound")) => Outcome::Gone(remote_id(&sending.upload)),
        (SendKind::Destroy, Some("notFound")) => Outcome::Destroyed(sending.upload.id),
        _ => Outcome::Refused(sending.upload.id, reason),
    }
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
