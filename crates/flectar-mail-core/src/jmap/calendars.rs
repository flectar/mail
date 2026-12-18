//! Calendars of JMAP accounts (draft-ietf-jmap-calendars). Their events are
//! kept as iCalendar through the JSCalendar conversion (see
//! [`crate::jscalendar`]), so the calendar layer shows them as it shows the
//! events of CalDAV calendars. The account's server is a calendar
//! connection of its own (see [`repo::jmap_calendars`]): the account's mail
//! worker keeps it as the server's session says, and the account's calendar
//! task syncs it. This device reads the calendars; changes made here don't
//! go up.

use super::client::{self, Answer, CORE_CAPABILITY, ConnectedClient};
use super::methods::{
    self, Changes, Kind, PAGE, done, list, objects, page_size, read_changes, strings, text,
};
use crate::caldav::sync::Synced;
use crate::db::Db;
use crate::db::repo::{
    self,
    jmap_calendars::{CalendarsPut, JmapConnection, Offered, Removed, Settled, StoredEvent},
};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{CalendarConnectionKind, now_ms};
use crate::sync::engine::SyncCtx;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const CAPABILITY: &str = "urn:ietf:params:jmap:calendars";
const USING: [&str; 2] = [CORE_CAPABILITY, CAPABILITY];
const MAX_LISTING_RESTARTS: usize = 3;
const MAX_CHANGE_PAGES: usize = 10_000;
const QUERY: &str = "CalendarEvent/query";

const CALENDARS: Kind = Kind {
    changes: "Calendar/changes",
    get: "Calendar/get",
    properties: Some(&[
        "id",
        "name",
        "description",
        "color",
        "sortOrder",
        "isSubscribed",
        "isVisible",
        "isDefault",
        "defaultAlertsWithTime",
        "defaultAlertsWithoutTime",
        "timeZone",
        "myRights",
    ]),
};

const EVENTS: Kind = Kind {
    changes: "CalendarEvent/changes",
    get: "CalendarEvent/get",
    properties: None,
};

/// The members of a CalendarEvent that JMAP adds to the JSCalendar Event
/// it is (draft section 5), and those Cyrus adds, which have no place in
/// the event's iCalendar.
const JMAP_MEMBERS: [&str; 11] = [
    "id",
    "baseEventId",
    "calendarIds",
    "isDraft",
    "isOrigin",
    "useDefaultAlerts",
    "utcStart",
    "utcEnd",
    "x-href",
    "blobId",
    "debugBlobId",
];

/// The session account that holds the user's calendars, when the server
/// offers them.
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

/// What the server of a session said of its calendars: the account on it
/// that holds them, or none when it offers no calendars this app reads.
pub(crate) type Offer = Option<String>;

/// Keeps the account's calendar connection as its server says, after a
/// pass of its mail: there while the server offers calendars, unless a
/// CalDAV server on the same site syncs them, as every event would show
/// twice. `known` holds what the server said in this session, which is
/// asked once. Mail syncs whatever happens here, and a server that can't
/// say leaves the connection as it was. Calendars that could not sign in
/// try again, as mail just did.
pub(crate) async fn offer(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    known: &mut Option<Offer>,
) {
    let outcome = async {
        let offer = match known.clone() {
            Some(offer) => offer,
            None => {
                let offer = ask(c).await?;
                *known = Some(offer.clone());
                offer
            }
        };
        keep(&ctx.calendar_db, account_id, &c.base_url, offer).await
    }
    .await;
    match outcome {
        Ok(Kept::AsWas) => {}
        // Mail just signed in as the calendars do, with the account's
        // password: they try again now rather than at their next poll, so
        // that they stop asking for a sign-in once the password is right.
        Ok(Kept::SignedOut) => ctx.calendars.nudge(Some(account_id)).await,
        Ok(Kept::Changed) => {
            ctx.calendars.refresh(account_id).await;
            ctx.calendars.nudge(Some(account_id)).await;
            ctx.bus.emit(CoreEvent::CalendarUpdated { account_id });
        }
        Err(error) => tracing::warn!(account_id, %error, "JMAP calendars could not be offered"),
    }
}

/// What [`keep`] did with the account's calendar connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Nothing, as it was as the server says.
    AsWas,
    /// Nothing, but its last sign-in failed.
    SignedOut,
    /// It changed.
    Changed,
}

/// What the server says of its calendars.
async fn ask(c: &ConnectedClient) -> Result<Offer> {
    let Some(remote) = remote_account(c) else {
        return Ok(None);
    };
    Ok(speaks_jscalendar(c, &remote).await?.then_some(remote))
}

/// Whether the server's events are of the JSCalendar this app reads,
/// version 2.0 (draft-ietf-calext-jscalendarbis), which has the `version`
/// member. A server of the earlier drafts, such as Cyrus 3.12, refuses to
/// be asked for it.
async fn speaks_jscalendar(c: &ConnectedClient, remote: &str) -> Result<bool> {
    let get = json!({"accountId": remote, "ids": [], "properties": ["version"]});
    let answer = c
        .calls(&USING, vec![(EVENTS.get, get)])
        .await
        .map_err(client::map_error)?
        .remove(0);
    match answer {
        Answer::Done(_) => Ok(true),
        Answer::Failed { kind, .. } if kind == "invalidArguments" => Ok(false),
        answer => Err(methods::failure(EVENTS.get, answer)),
    }
}

/// Keeps the account's calendar connection as `offer` says.
async fn keep(db: &Db, account_id: i64, base_url: &str, offer: Offer) -> Result<Kept> {
    let (url, wanted) = (base_url.to_owned(), offer.clone());
    if let Some(kept) = db
        .read(move |conn| kept(conn, account_id, &url, wanted.as_deref()))
        .await?
    {
        return Ok(kept);
    }
    let base_url = base_url.to_owned();
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let changed = match syncing(&tx, account_id, &base_url, offer.as_deref())? {
            Some(remote) => {
                repo::jmap_calendars::offer(&tx, account_id, &base_url, remote)? != Offered::Kept
            }
            None => repo::jmap_calendars::withdraw(&tx, account_id)?,
        };
        tx.commit()?;
        Ok(if changed { Kept::Changed } else { Kept::AsWas })
    })
    .await
}

/// What [`keep`] would do with the account's connection, if it would not
/// change it.
fn kept(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    offer: Option<&str>,
) -> Result<Option<Kept>> {
    let as_offered = match syncing(conn, account_id, base_url, offer)? {
        Some(remote) => repo::jmap_calendars::offered(conn, account_id, base_url, remote)?,
        None => repo::jmap_calendars::of_account(conn, account_id)?.is_none(),
    };
    if !as_offered {
        return Ok(None);
    }
    Ok(Some(
        if repo::jmap_calendars::waits_for_sign_in(conn, account_id)? {
            Kept::SignedOut
        } else {
            Kept::AsWas
        },
    ))
}

/// The account on the server whose calendars sync, as `offer` says, unless
/// a CalDAV server on the same site syncs them.
fn syncing<'a>(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    offer: Option<&'a str>,
) -> Result<Option<&'a str>> {
    let Some(remote) = offer else {
        return Ok(None);
    };
    let caldav = repo::caldav::account_connections(conn, account_id)?
        .iter()
        .any(|connection| {
            connection.kind == CalendarConnectionKind::Generic
                && same_site(&connection.base_url, base_url)
        });
    Ok((!caldav).then_some(remote))
}

/// Stops syncing the account's JMAP calendars when the CalDAV server at
/// `caldav_url` is on their server's site, as it syncs the same calendars,
/// which the user chose it for. Whether it did.
pub(crate) fn give_way(conn: &Connection, account_id: i64, caldav_url: &str) -> Result<bool> {
    match repo::jmap_calendars::of_account(conn, account_id)? {
        Some(connection) if same_site(&connection.base_url, caldav_url) => {
            repo::jmap_calendars::withdraw(conn, account_id)
        }
        _ => Ok(false),
    }
}

/// Whether two servers' addresses are on one site (see
/// [`crate::link_safety::same_site`]).
pub(crate) fn same_site(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    a.host()
        .zip(b.host())
        .is_some_and(|(a, b)| crate::link_safety::same_site(&a, &b))
}

/// Brings the calendars of a JMAP connection up to date with its server.
pub(crate) async fn sync(db: &Db, c: &ConnectedClient, connection_id: i64) -> Result<Synced> {
    let remote = remote_account(c)
        .ok_or_else(|| CoreError::Jmap("the server no longer offers calendars".into()))?;
    let (base_url, opened) = (c.base_url.clone(), remote.clone());
    let connection = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let connection = repo::jmap_calendars::open(&tx, connection_id, &base_url, &opened)?;
            tx.commit()?;
            Ok(connection)
        })
        .await?;
    let Some(connection) = connection else {
        return Ok(Synced::default());
    };
    let source = Source {
        db,
        c,
        remote: &remote,
        page: page_size(c),
        connection,
    };
    let synced = source.pull().await?;
    let at = now_ms();
    db.write(move |conn| repo::jmap_calendars::synced(conn, connection_id, at))
        .await?;
    Ok(synced)
}

struct Source<'a> {
    db: &'a Db,
    c: &'a ConnectedClient,
    remote: &'a str,
    page: usize,
    connection: JmapConnection,
}

impl Source<'_> {
    async fn calls(&self, calls: Vec<(&str, Value)>) -> Result<Vec<Answer>> {
        self.c.calls(&USING, calls).await.map_err(client::map_error)
    }

    /// Brings the calendars and their events up to date with the server.
    async fn pull(&self) -> Result<Synced> {
        let mut synced = Synced::default();
        let (Some(calendar_state), Some(event_state)) = (
            self.connection.calendar_state.clone(),
            self.connection.event_state.clone(),
        ) else {
            // The first sync, or one after a listing that didn't finish,
            // lists everything.
            synced.changed = self
                .store_calendars(self.list_calendars().await?, true)
                .await?
                .changed;
            let known = self.known_calendars().await?;
            synced.changed |= self.list_events(&known).await?;
            return Ok(synced);
        };
        // One request asks for the changes of both.
        let mut calls = self.change_calls(&CALENDARS, &calendar_state, 0);
        calls.extend(self.change_calls(&EVENTS, &event_state, 3));
        let mut answers = self.calls(calls).await?.into_iter();
        let calendars = read_changes(&CALENDARS, &mut answers)?;
        let events = read_changes(&EVENTS, &mut answers)?;
        let put = match calendars {
            Some(calendars) if !calendars.more => self.store_calendars(calendars, false).await?,
            // Calendars are few, so any doubt lists them again.
            _ => {
                self.store_calendars(self.list_calendars().await?, true)
                    .await?
            }
        };
        synced.changed = put.changed;
        let known = self.known_calendars().await?;
        let events = match events {
            // Events of a calendar the user subscribed to again were left
            // out, and no change of events tells of them.
            Some(events) if !put.widened => events,
            _ => {
                synced.changed |= self.list_events(&known).await?;
                return Ok(synced);
            }
        };
        if !put.new_defaults.is_empty() {
            synced.changed |= self.take_new_defaults(&put.new_defaults, &known).await?;
        }
        if !self
            .follow_events(event_state, events, &known, &mut synced)
            .await?
        {
            synced.changed |= self.list_events(&known).await?;
        }
        Ok(synced)
    }

    /// A /changes call of `kind` since `since` and gets of what it created
    /// and updated, to go at position `first` of a request.
    fn change_calls(&self, kind: &Kind, since: &str, first: usize) -> Vec<(&'static str, Value)> {
        methods::change_calls(kind, self.remote, self.page, since, first)
    }

    /// Every calendar of the account, as changes that leave none out.
    async fn list_calendars(&self) -> Result<Changes> {
        let get =
            json!({"accountId": self.remote, "ids": null, "properties": CALENDARS.properties});
        let answer = self.calls(vec![(CALENDARS.get, get)]).await?.remove(0);
        let response = done(answer, CALENDARS.get)?;
        Ok(Changes {
            state: text(&response, "state", CALENDARS.get)?,
            objects: list(response),
            destroyed: Vec::new(),
            more: false,
        })
    }

    /// Stores changed calendars, or with `listed`, every one there is.
    async fn store_calendars(&self, calendars: Changes, listed: bool) -> Result<CalendarsPut> {
        let Changes {
            objects,
            destroyed,
            state,
            ..
        } = calendars;
        let connection = self.connection.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let removed = if listed {
                    Removed::Unlisted
                } else {
                    Removed::Destroyed(&destroyed)
                };
                let put = repo::jmap_calendars::put_calendars(&tx, &connection, &objects, removed)?;
                repo::jmap_calendars::set_calendar_state(&tx, connection.id, &state)?;
                // A listing finds the events of a calendar the user
                // subscribed to again, and until one finishes, the syncs
                // after list them again.
                if put.widened {
                    repo::jmap_calendars::set_event_state(&tx, connection.id, None)?;
                }
                tx.commit()?;
                Ok(put)
            })
            .await
    }

    /// The calendars of the server, as stored.
    async fn known_calendars(&self) -> Result<HashMap<String, Value>> {
        let connection_id = self.connection.id;
        self.db
            .read(move |conn| repo::jmap_calendars::calendars(conn, connection_id))
            .await
    }

    /// Converts again the events that take the default alerts of
    /// `calendars`, which changed. Whether an event reads differently.
    async fn take_new_defaults(
        &self,
        calendars: &HashSet<String>,
        known: &HashMap<String, Value>,
    ) -> Result<bool> {
        let (connection_id, ids) = (self.connection.id, calendars.clone());
        let objects = self
            .db
            .read(move |conn| repo::jmap_calendars::taking_defaults(conn, connection_id, &ids))
            .await?;
        let mut changed = false;
        for chunk in objects.chunks(PAGE) {
            let events = chunk
                .iter()
                .filter_map(|object| serde_json::from_str(object).ok())
                .collect();
            changed |= self
                .store_events(prepare_all(events, known), Vec::new(), None, false)
                .await?
                .changed;
        }
        Ok(changed)
    }

    /// Applies changes of events since `since`, and follows those after
    /// them while the server has more. Returns false when the server can't
    /// tell the changes any more.
    async fn follow_events(
        &self,
        mut since: String,
        mut changes: Changes,
        known: &HashMap<String, Value>,
        synced: &mut Synced,
    ) -> Result<bool> {
        for _ in 0..MAX_CHANGE_PAGES {
            let Changes {
                objects,
                destroyed,
                state,
                more,
            } = changes;
            let settled = self
                .store_events(
                    prepare_all(objects, known),
                    destroyed,
                    Some(state.clone()),
                    true,
                )
                .await?;
            synced.changed |= settled.changed;
            synced.add_new_events(settled.added);
            if !more {
                return Ok(true);
            }
            if state == since {
                return Err(CoreError::Jmap(
                    "CalendarEvent/changes did not advance its state while reporting more changes"
                        .into(),
                ));
            }
            since = state;
            let calls = self.change_calls(&EVENTS, &since, 0);
            let mut answers = self.calls(calls).await?.into_iter();
            changes = match read_changes(&EVENTS, &mut answers)? {
                Some(changes) => changes,
                None => return Ok(false),
            };
        }
        Err(CoreError::Jmap(
            "CalendarEvent/changes exceeded the pagination safety limit".into(),
        ))
    }

    /// Lists every event in pages, and removes those the server no longer
    /// has. The state is read first, so changes made while paging come
    /// next time. Events that come or go meanwhile move the pages after
    /// them, so the listing starts over when it finds some did. Positions
    /// aren't checked, as Cyrus answers 0 for every page of a query
    /// without a filter.
    async fn list_events(&self, known: &HashMap<String, Value>) -> Result<bool> {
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
                    calls.push((EVENTS.get, json!({"accountId": self.remote, "ids": []})));
                }
                let query = format!("c{}", calls.len());
                calls.push((
                    QUERY,
                    json!({
                        "accountId": self.remote, "position": position, "limit": self.page,
                        "calculateTotal": true,
                    }),
                ));
                calls.push((
                    EVENTS.get,
                    json!({
                        "accountId": self.remote,
                        "#ids": {"resultOf": query, "name": QUERY, "path": "/ids"},
                    }),
                ));
                let mut answers = self.calls(calls).await?.into_iter();
                let mut answer = || answers.next().expect("calls answers every call");
                if state.is_none() {
                    let response = done(answer(), EVENTS.get)?;
                    state = Some(text(&response, "state", EVENTS.get)?);
                }
                let response = done(answer(), QUERY)?;
                let events = objects(answer(), EVENTS.get)?;
                let page_state = text(&response, "queryState", QUERY)?;
                let total = response["total"].as_u64().ok_or_else(|| {
                    CoreError::Jmap(format!("{QUERY} omitted its requested total"))
                })?;
                let ids = strings(&response["ids"]);
                if expected_total.is_some_and(|known| known != total)
                    || (ids.is_empty() && (position as u64) < total)
                {
                    continue 'restart;
                }
                if query_state
                    .as_ref()
                    .is_some_and(|known| known != &page_state)
                {
                    let since = state.as_deref().expect("read with the first page");
                    if self.events_came_or_went(since).await? {
                        continue 'restart;
                    }
                }
                query_state = Some(page_state);
                expected_total.get_or_insert(total);
                listed.extend(ids);
                changed |= self
                    .store_events(prepare_all(events, known), Vec::new(), None, false)
                    .await?
                    .changed;
                if (listed.len() as u64) < total {
                    continue;
                }
                let listed = listed.into_iter().collect::<HashSet<_>>();
                if listed.len() as u64 != total {
                    continue 'restart;
                }
                let state = state.take().expect("read with the first page");
                let connection = self.connection.clone();
                let pruned = self
                    .db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let settled = repo::jmap_calendars::prune(&tx, &connection, &listed)?;
                        repo::jmap_calendars::set_event_state(&tx, connection.id, Some(&state))?;
                        tx.commit()?;
                        Ok(settled.changed)
                    })
                    .await?;
                return Ok(changed || pruned);
            }
        }
        Err(CoreError::Jmap(format!(
            "{QUERY} results changed repeatedly while paging; retrying later"
        )))
    }

    /// Whether events came or went since `since`. Changes of events alone
    /// leave the pages of a listing as they were, as do the new states
    /// Cyrus gives events whose alerts it schedules, with no change of
    /// them to tell.
    async fn events_came_or_went(&self, since: &str) -> Result<bool> {
        let changes =
            json!({"accountId": self.remote, "sinceState": since, "maxChanges": self.page});
        let answer = self.calls(vec![(EVENTS.changes, changes)]).await?.remove(0);
        Ok(match answer {
            Answer::Done(changes) => {
                changes["hasMoreChanges"].as_bool() == Some(true)
                    || !strings(&changes["created"]).is_empty()
                    || !strings(&changes["destroyed"]).is_empty()
            }
            Answer::Failed { .. } => true,
        })
    }

    /// Stores events the server sent and removes those it destroyed, and
    /// records `state` with them. With `notify`, the events that show for
    /// the first time are told of.
    async fn store_events(
        &self,
        events: Vec<StoredEvent>,
        destroyed: Vec<String>,
        state: Option<String>,
        notify: bool,
    ) -> Result<Settled> {
        if events.is_empty() && destroyed.is_empty() && state.is_none() {
            return Ok(Settled::default());
        }
        let connection = self.connection.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let settled = repo::jmap_calendars::put_events(
                    &tx,
                    &connection,
                    &events,
                    &destroyed,
                    notify,
                )?;
                if let Some(state) = &state {
                    repo::jmap_calendars::set_event_state(&tx, connection.id, Some(state))?;
                }
                tx.commit()?;
                Ok(settled)
            })
            .await
    }
}

fn prepare_all(objects: Vec<Value>, known: &HashMap<String, Value>) -> Vec<StoredEvent> {
    objects
        .into_iter()
        .filter_map(|object| prepare(object, known))
        .collect()
}

/// An event the server sent, with the iCalendar it converts to. `known`
/// are the server's calendars, whose default alerts it may take. None when
/// it has no id or UID.
fn prepare(object: Value, known: &HashMap<String, Value>) -> Option<StoredEvent> {
    let Value::Object(mut event) = object else {
        return None;
    };
    let remote_id = event.get("id").and_then(Value::as_str)?.to_owned();
    let Some(uid) = event.get("uid").and_then(Value::as_str).map(str::to_owned) else {
        tracing::warn!(event = %remote_id, "a JMAP calendar event has no UID");
        return None;
    };
    let object = serde_json::to_string(&event).ok()?;
    let calendar_ids = calendar_ids(&event);
    let recurrence_id = event
        .get("recurrenceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_alerts = event.get("useDefaultAlerts").and_then(Value::as_bool) == Some(true);
    if default_alerts {
        take_default_alerts(&mut event, &calendar_ids, known);
    }
    for member in JMAP_MEMBERS {
        event.remove(member);
    }
    let ical = match crate::jscalendar::to_icalendar(&event) {
        Ok(ical) => Some(ical),
        Err(error) => {
            tracing::warn!(event = %remote_id, %error, "a JMAP calendar event can't be read");
            None
        }
    };
    Some(StoredEvent {
        remote_id,
        uid,
        recurrence_id,
        calendar_ids,
        default_alerts,
        object,
        ical,
    })
}

/// The calendars an event is in.
fn calendar_ids(event: &Map<String, Value>) -> Vec<String> {
    event
        .get("calendarIds")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, member)| member.as_bool() == Some(true))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Gives an event that takes the default alerts of its calendars those
/// alerts, of every calendar it is in, for events with a time or for those
/// without (draft section 6.1). Its own alerts only keep the dismissals of
/// default alerts, which have the same ids, and the alerts that snooze
/// them (sections 6.2 and 6.3).
fn take_default_alerts(
    event: &mut Map<String, Value>,
    calendar_ids: &[String],
    known: &HashMap<String, Value>,
) {
    let key = if event.get("showWithoutTime").and_then(Value::as_bool) == Some(true) {
        "defaultAlertsWithoutTime"
    } else {
        "defaultAlertsWithTime"
    };
    let own = match event.remove("alerts") {
        Some(Value::Object(own)) => own,
        _ => Map::new(),
    };
    let mut alerts = Map::new();
    for id in calendar_ids {
        let Some(defaults) = known.get(id).and_then(|calendar| calendar[key].as_object()) else {
            continue;
        };
        for (alert_id, alert) in defaults {
            let mut alert = alert.clone();
            if let (Some(alert), Some(acknowledged)) = (
                alert.as_object_mut(),
                own.get(alert_id).and_then(|own| own.get("acknowledged")),
            ) {
                alert.insert("acknowledged".into(), acknowledged.clone());
            }
            alerts.insert(alert_id.clone(), alert);
        }
    }
    for (alert_id, alert) in own {
        let snoozes = alert["relatedTo"].as_object().is_some_and(|related| {
            related.iter().any(|(to, relation)| {
                alerts.contains_key(to) && relation["relation"]["snooze"] == Value::Bool(true)
            })
        });
        if snoozes {
            alerts.entry(alert_id).or_insert(alert);
        }
    }
    if !alerts.is_empty() {
        event.insert("alerts".into(), Value::Object(alerts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(offset: &str) -> Value {
        json!({"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": offset}})
    }

    fn known() -> HashMap<String, Value> {
        HashMap::from([
            (
                "a".to_owned(),
                json!({
                    "id": "a",
                    "defaultAlertsWithTime": {"k1": alert("-PT10M")},
                    "defaultAlertsWithoutTime": {"k2": alert("-PT15H")},
                }),
            ),
            (
                "b".to_owned(),
                json!({"id": "b", "defaultAlertsWithTime": {"k3": alert("-PT1H")}}),
            ),
        ])
    }

    fn standup() -> Value {
        let mut dismissed = alert("-PT10M");
        dismissed["acknowledged"] = json!("2026-12-10T08:51:00Z");
        json!({
            "@type": "Event", "id": "e1", "uid": "u1@example.com",
            "calendarIds": {"a": true, "b": true}, "isDraft": false, "isOrigin": true,
            "useDefaultAlerts": true, "utcStart": "2026-12-10T08:00:00Z",
            "title": "Standup", "start": "2026-12-10T09:00:00",
            "timeZone": "Europe/Madrid", "duration": "PT15M",
            "alerts": {
                "k1": dismissed,
                "own": alert("-PT5M"),
                "snoozed": {
                    "@type": "Alert",
                    "trigger": {"@type": "AbsoluteTrigger", "when": "2026-12-10T08:55:00Z"},
                    "relatedTo": {"k1": {"@type": "Relation", "relation": {"snooze": true}}},
                },
            },
        })
    }

    /// The event an iCalendar object holds.
    fn read(ical: &str) -> Map<String, Value> {
        let mut events = crate::jscalendar::from_icalendar(ical).unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    fn alert_ids(event: &Map<String, Value>) -> Vec<&str> {
        let mut ids = event["alerts"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn events_take_the_default_alerts_of_their_calendars() {
        let prepared = prepare(standup(), &known()).unwrap();
        assert_eq!(
            (prepared.remote_id.as_str(), prepared.uid.as_str()),
            ("e1", "u1@example.com")
        );
        assert_eq!(prepared.calendar_ids, ["a", "b"]);
        assert!(prepared.default_alerts && prepared.recurrence_id.is_none());
        // The event is kept as the server sent it.
        let sent: Value = serde_json::from_str(&prepared.object).unwrap();
        assert_eq!(sent, standup());
        // Its iCalendar has the alerts of both calendars, the dismissal of
        // one of them and its snooze, but not the event's own alert, and
        // none of the members only JMAP has.
        let event = read(&prepared.ical.unwrap());
        assert_eq!(alert_ids(&event), ["k1", "k3", "snoozed"]);
        assert_eq!(
            event["alerts"]["k1"]["acknowledged"],
            "2026-12-10T08:51:00Z"
        );
        assert_eq!(event["alerts"]["k3"]["trigger"]["offset"], "-PT1H");
        for member in JMAP_MEMBERS {
            assert!(!event.contains_key(member), "{member}");
        }
        assert_eq!(event["title"], "Standup");

        // A day takes the alerts for days.
        let mut day = standup();
        day["showWithoutTime"] = json!(true);
        day["start"] = json!("2026-12-10T00:00:00");
        day["duration"] = json!("P1D");
        day.as_object_mut().unwrap().remove("timeZone");
        let event = read(&prepare(day, &known()).unwrap().ical.unwrap());
        assert_eq!(alert_ids(&event), ["k2"]);
        // An event with alerts of its own keeps them.
        let mut own = standup();
        own["useDefaultAlerts"] = json!(false);
        let prepared = prepare(own, &known()).unwrap();
        assert!(!prepared.default_alerts);
        let event = read(&prepared.ical.unwrap());
        assert_eq!(alert_ids(&event), ["k1", "own", "snoozed"]);
    }

    #[test]
    fn events_without_an_id_or_uid_are_left_out() {
        let mut nameless = standup();
        nameless.as_object_mut().unwrap().remove("uid");
        assert!(prepare(nameless, &known()).is_none());
        let mut idless = standup();
        idless.as_object_mut().unwrap().remove("id");
        assert!(prepare(idless, &known()).is_none());
        assert!(prepare(json!("e1"), &known()).is_none());
        // One that can't be converted is kept, without its iCalendar.
        let mut broken = standup();
        broken["start"] = json!("next Tuesday");
        let prepared = prepare(broken, &known()).unwrap();
        assert!(prepared.ical.is_none());
    }

    #[test]
    fn servers_on_one_site_are_told_apart_from_others() {
        for (a, b, same) in [
            (
                "https://api.example.net",
                "https://caldav.example.net",
                true,
            ),
            (
                "https://jmap.example.com/jmap",
                "https://example.com/dav/",
                true,
            ),
            ("https://example.com", "https://example.org", false),
            ("http://127.0.0.1:8080", "http://127.0.0.1:9090/dav", true),
            ("http://127.0.0.1", "http://127.0.0.2", false),
            ("not an address", "https://example.com", false),
        ] {
            assert_eq!(same_site(a, b), same, "{a} {b}");
        }
    }

    #[test]
    fn a_caldav_server_on_their_site_takes_the_calendars_over() {
        let conn = crate::db::testutil::calendar_conn();
        repo::jmap_calendars::offer(&conn, 1, "https://jmap.example.com", "u1").unwrap();
        assert!(!give_way(&conn, 1, "https://caldav.example.org/").unwrap());
        assert!(!give_way(&conn, 2, "https://caldav.example.com/").unwrap());
        assert!(
            repo::jmap_calendars::of_account(&conn, 1)
                .unwrap()
                .is_some()
        );
        assert!(give_way(&conn, 1, "https://caldav.example.com/dav/").unwrap());
        assert!(
            repo::jmap_calendars::of_account(&conn, 1)
                .unwrap()
                .is_none()
        );
        assert!(!give_way(&conn, 1, "https://caldav.example.com/dav/").unwrap());
    }
}
