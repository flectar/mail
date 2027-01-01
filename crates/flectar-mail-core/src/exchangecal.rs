//! The calendars of Exchange accounts over Exchange Web Services (#809),
//! read only for now. They are the calendar folders of the account's
//! mailbox (see [`crate::exchange::calendar`]), each a calendar of the
//! account's `exchange` connection, which signs in as its mail does.
//!
//! An event is stored as the iCalendar the app keeps every event as, made
//! from its properties by way of JSCalendar, whose writer the calendars of
//! JMAP accounts use too ([`crate::jscalendar::to_icalendar`]): a series
//! is its master with the rule of its pattern, the occurrences deleted
//! from it as excluded, and those changed on their own as overrides. Its
//! href is the item's id, and its etag the item's change key, which
//! changes with any of its occurrences.
//!
//! An event keeps the time zone it was made in, by its id or by the rules
//! Exchange has of it (see [`crate::exchange::time_zone`]). A single event
//! in a zone no id names is kept in UTC, which says when it is as well.
//!
//! An occurrence the user was invited to without its series is an item of
//! its own ("orphan instance", [MS-OXOCAL]), and several of one series share
//! their UID, so each is known by an id of its own (see
//! [`crate::calendar::lone_occurrence`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use jiff::tz::TimeZone;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::caldav::push::sync_failure;
use crate::caldav::sync::Synced;
use crate::caldav::task::error_text;
use crate::calendar::{iana_wall, lone_occurrence, parse_ics_on};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::caldav::ConnectionConfig;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, NewEventInfo};
use crate::exchange::calendar::{
    CalendarItem, Change, Day, Days, End, Index, ItemType, Pattern, Recurrence, Response, Role,
    Sensitivity,
};
use crate::exchange::mail::BATCH;
use crate::exchange::time_zone;
use crate::exchange::{Client, Problem, TOO_LARGE};
use crate::jscalendar::uuid5;
use crate::models::{AccountConfig, Address, Calendar, CalendarConnectionKind, now_ms};
use crate::sync::engine::SyncCtx;

/// What Exchange answers for a sync state it no longer takes, which has
/// the folder listed again, and for a folder or an item that is gone.
const INVALID_SYNC_STATE: &str = "ErrorInvalidSyncStateData";
const FOLDER_NOT_FOUND: &str = "ErrorFolderNotFound";
const SYNC_FOLDER_NOT_FOUND: &str = "ErrorSyncFolderNotFound";
const ITEM_NOT_FOUND: &str = "ErrorItemNotFound";
/// What it answers for an item whose properties can't be read, which no
/// retry changes. Without its description it may be read all the same
/// ("ResponseCode", EWS reference).
const UNREADABLE: [&str; 5] = [
    TOO_LARGE,
    "ErrorItemCorrupt",
    "ErrorCorruptData",
    "ErrorContentConversionFailed",
    "ErrorInvalidPropertyRequest",
];

/// How often the server may fail at an event, or at a part of one, before a
/// sync leaves the others for the next: finding out which it fails at takes
/// several requests each time.
const MAX_FAILURES: usize = 20;

/// The pages of changes one calendar reads at most in a cycle, of 512
/// changes each.
const MAX_PAGES: usize = 1_000;

/// Who the user is in a meeting: the account's address, or one it sends
/// from.
pub(crate) struct Me<'a> {
    pub(crate) email: &'a str,
    pub(crate) own: &'a OwnAddresses,
}

impl Me<'_> {
    fn is(&self, email: &str) -> bool {
        let email = email.trim();
        (!email.is_empty() && email.eq_ignore_ascii_case(self.email.trim()))
            || self.own.contains(email)
    }
}

/// One cycle of the account's Exchange connection: the mailbox's calendar
/// folders when `refresh_list` asks for them or none are known yet, then
/// the changes to each calendar that syncs. Also says whether the folders
/// were listed.
pub(crate) async fn sync_connection(
    db: &Db,
    client: &Client,
    connection: &ConnectionConfig,
    me: &Me<'_>,
    refresh_list: bool,
) -> Result<(Synced, bool)> {
    let connection_id = connection.id;
    let mut calendars = db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection_id))
        .await?;
    let mut synced = Synced::default();
    let listing = refresh_list || calendars.is_empty();
    if listing {
        let mut folders = client.calendar_folders().await.map_err(signed_out)?;
        // The mailbox's own Calendar first, as Outlook shows it.
        folders.sort_by_key(|folder| !folder.default);
        let listed = connection.clone();
        let before = shown(&calendars);
        calendars = db
            .write(move |conn| {
                let tx = conn.transaction()?;
                // An empty answer is never a reason to forget every
                // calendar.
                if !folders.is_empty() {
                    for folder in &folders {
                        repo::caldav::upsert_calendar(
                            &tx,
                            &listed,
                            &folder.id,
                            Some(&folder.name),
                            None,
                            true,
                        )?;
                    }
                    let ids: HashSet<String> =
                        folders.iter().map(|folder| folder.id.clone()).collect();
                    repo::caldav::retain_calendars(&tx, listed.id, &ids)?;
                }
                let calendars = repo::caldav::connection_calendars(&tx, listed.id)?;
                tx.commit()?;
                Ok(calendars)
            })
            .await?;
        synced.changed |= shown(&calendars) != before;
    }
    for calendar in calendars.into_iter().filter(|calendar| calendar.enabled) {
        match sync_calendar(db, client, &calendar, me, &mut synced).await {
            Ok(()) => {}
            // What synced before counts all the same.
            Err(error) if stops_all(&error) => {
                stop(&mut synced, error);
                break;
            }
            Err(error) => {
                tracing::warn!(
                    calendar_id = calendar.id,
                    %error,
                    "Exchange calendar sync failed"
                );
                let name = calendar.display_name.as_deref();
                synced
                    .calendar_error
                    .get_or_insert_with(|| sync_failure(name, &error));
            }
        }
    }
    Ok((synced, listing))
}

/// What the list of calendars shows of each.
fn shown(calendars: &[Calendar]) -> Vec<(i64, Option<String>)> {
    calendars
        .iter()
        .map(|calendar| (calendar.id, calendar.display_name.clone()))
        .collect()
}

/// A sign-in the server turned down waits for the user, as the account's
/// mail does.
fn signed_out(error: CoreError) -> CoreError {
    match error {
        CoreError::Auth(_) => CoreError::NeedsReauth,
        error => error,
    }
}

/// Where the sync of a calendar is, as `calendars.sync_token` keeps it.
///
/// Exchange tells each change once, and an event's deletion only for a state
/// that has the event ("Determining What Differences To Download",
/// [MS-OXCFXICS]). So a state is kept with the events whose last change isn't
/// here yet: those to ask for by their ids, which a sync didn't get to or
/// the server failed at, and those that are gone.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Place {
    /// The sync state Exchange gave last. None until all of the folder was
    /// listed once.
    state: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<String, Pending>,
    /// The events to take off the calendar.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    gone: BTreeSet<String>,
}

/// An event to ask for.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Pending {
    /// How many times the server failed at it.
    tries: u32,
    /// When to ask for it.
    at: i64,
    /// It is news when the calendar doesn't have it yet, unlike what was
    /// there when the folder was listed.
    news: bool,
    /// What the server failed with, unless the calendar has some of the
    /// event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    missing: Option<String>,
}

impl Place {
    /// The place `token` keeps, or the start without one it can read.
    fn of(token: Option<String>) -> Self {
        token
            .and_then(|token| serde_json::from_str(&token).ok())
            .unwrap_or_default()
    }

    /// The events whose time to be asked for has come, those the server
    /// failed at least first.
    fn due(&self, now: i64) -> Vec<String> {
        let mut due: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.at <= now)
            .collect();
        due.sort_by_key(|(_, pending)| pending.tries);
        due.into_iter().map(|(href, _)| href.clone()).collect()
    }

    /// Has the event `href`, which changed, asked for at once.
    fn note(&mut self, href: &str, news: bool) {
        let pending = self
            .pending
            .entry(href.to_owned())
            .or_insert_with(|| Pending {
                news,
                ..Pending::default()
            });
        pending.at = 0;
    }

    /// Puts off the event `href`, which the server failed at: for two
    /// minutes at first, and for twice as long each time, up to 17 hours.
    fn put_off(&mut self, href: String, missing: Option<String>, now: i64) {
        let pending = self.pending.entry(href).or_default();
        pending.tries += 1;
        pending.at = now + (60_000_i64 << pending.tries.min(10));
        pending.missing = missing;
    }

    /// The error of a calendar that lacks events, if this one does.
    fn check(&self) -> Result<()> {
        let mut missing = self
            .pending
            .values()
            .filter_map(|pending| pending.missing.as_deref());
        let Some(error) = missing.next() else {
            return Ok(());
        };
        let events = match missing.count() {
            0 => "an event".to_owned(),
            others => format!("{} events", others + 1),
        };
        Err(CoreError::Exchange(format!(
            "{events} couldn't be read for now ({error})"
        )))
    }
}

/// A calendar that is all here up to a state of its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AtState {
    calendar_id: i64,
    folder: String,
    state: String,
}

/// The connection's calendars that sync, when each synced to the end and no
/// event of theirs is left to read.
pub(crate) fn all_synced(conn: &Connection, connection_id: i64) -> Result<Option<Vec<AtState>>> {
    let calendars = repo::caldav::connection_calendars(conn, connection_id)?;
    // Without any, the folders are to be listed.
    if calendars.is_empty() {
        return Ok(None);
    }
    let mut synced = Vec::new();
    for calendar in calendars.into_iter().filter(|calendar| calendar.enabled) {
        let (_, token) = repo::caldav::sync_state(conn, calendar.id)?;
        let place = Place::of(token);
        let Some(state) = place.state else {
            return Ok(None);
        };
        if !place.pending.is_empty() || !place.gone.is_empty() {
            return Ok(None);
        }
        synced.push(AtState {
            calendar_id: calendar.id,
            folder: calendar.url,
            state,
        });
    }
    Ok(Some(synced))
}

/// Asks whether anything changed in `calendars`. Returns them with the states
/// their folders are in now, or `None` once one has news or can't say.
pub(crate) async fn without_news(
    client: &Client,
    calendars: &[AtState],
) -> Result<Option<Vec<AtState>>> {
    let mut now = Vec::new();
    for calendar in calendars {
        let page = client
            .calendar_changes(&calendar.folder, Some(&calendar.state))
            .await?;
        match page {
            Ok(page) if page.last && page.changes.is_empty() => now.push(AtState {
                state: page.state,
                ..calendar.clone()
            }),
            _ => return Ok(None),
        }
    }
    Ok(Some(now))
}

/// Notes that `calendars` synced, each to its state.
pub(crate) fn keep_states(conn: &Connection, calendars: Vec<AtState>) -> Result<()> {
    for calendar in calendars {
        let place = Place {
            state: Some(calendar.state),
            ..Place::default()
        };
        let token = serde_json::to_string(&place)?;
        let id = calendar.calendar_id;
        repo::caldav::set_sync_state(conn, id, None, Some(&token), now_ms())?;
    }
    Ok(())
}

/// Whether `error` holds for every calendar of the mailbox: they share the
/// sign-in, and how much the server takes before it asks to wait.
pub(crate) fn stops_all(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::NeedsReauth
            | CoreError::Offline
            | CoreError::Auth(_)
            | CoreError::RateLimited { .. }
    )
}

/// Ends a sync with `error` (see [`stops_all`]).
pub(crate) fn stop(synced: &mut Synced, error: CoreError) {
    tracing::warn!(%error, "Exchange calendars stopped syncing");
    let error = signed_out(error);
    synced.calendar_error = Some(error_text(&error));
    synced.stopped = Some(error);
}

/// One calendar's changes since its last sync, or all its events at first
/// and when Exchange no longer takes the state it was at. The events are
/// stored as they are read, a request at a time, always with the place that
/// says what is left, so a sync cut off anywhere goes on from there. `synced`
/// hears of what is stored, also when something later fails.
async fn sync_calendar(
    db: &Db,
    client: &Client,
    calendar: &Calendar,
    me: &Me<'_>,
    synced: &mut Synced,
) -> Result<()> {
    let calendar_id = calendar.id;
    let (mut place, mut etags) = db
        .read(move |conn| {
            let (_, token) = repo::caldav::sync_state(conn, calendar_id)?;
            let etags: HashMap<String, Option<String>> =
                repo::calendar::hrefs_for_calendar(conn, calendar_id)?
                    .into_iter()
                    .map(|(_, href, etag)| (href, etag))
                    .collect();
            Ok((Place::of(token), etags))
        })
        .await?;
    let mut state = place.state.take();
    // While the folder is listed whole, every event it has. Its state is
    // kept only once it is all listed, when the events it no longer has go.
    let mut listed: Option<HashSet<String>> = state.is_none().then(HashSet::new);
    let mut reading = Reading {
        client,
        me,
        folder: &calendar.url,
        failures: 0,
    };
    for _ in 0..MAX_PAGES {
        let page = match client
            .calendar_changes(&calendar.url, state.as_deref())
            .await?
        {
            Ok(page) => page,
            Err(problem) if problem.code() == INVALID_SYNC_STATE && listed.is_none() => {
                state = None;
                listed = Some(HashSet::new());
                continue;
            }
            Err(problem) if matches!(problem.code(), FOLDER_NOT_FOUND | SYNC_FOLDER_NOT_FOUND) => {
                db.write(move |conn| repo::caldav::forget_calendar(conn, calendar_id))
                    .await?;
                synced.changed = true;
                return Ok(());
            }
            Err(problem) => return Err(client.error(problem)),
        };
        let mut wanted = Vec::new();
        let mut seen = HashSet::new();
        for change in &page.changes {
            match change {
                Change::Changed {
                    id,
                    key,
                    event,
                    new,
                } => {
                    if !*event {
                        continue;
                    }
                    place.gone.remove(id);
                    if let Some(listed) = &mut listed {
                        listed.insert(id.clone());
                        // A listing has every event as new. The calendar may
                        // have it as it is, and one that the server failed at
                        // waits for the others. A change is read also with
                        // the change key the calendar has, as an event that
                        // moves can keep it.
                        let kept = key.is_some() && etags.get(id) == Some(key);
                        let pending = place.pending.get(id);
                        let failed = pending.is_some_and(|pending| pending.tries > 0);
                        if *new && (kept || failed) {
                            continue;
                        }
                    }
                    if seen.insert(id.clone()) {
                        wanted.push(id.clone());
                    }
                }
                Change::Deleted { id } => {
                    place.pending.remove(id);
                    place.gone.insert(id.clone());
                }
            }
        }
        if page.last {
            if let Some(listed) = &listed {
                let gone = etags.keys().filter(|href| !listed.contains(*href));
                place.gone.extend(gone.cloned());
                place.pending.retain(|href, _| listed.contains(href));
            }
            let due = place.due(now_ms()).into_iter();
            wanted.extend(due.filter(|id| !seen.contains(id)));
        }
        let incremental = listed.is_none();
        if incremental || page.last {
            // Exchange won't tell of these changes again, so what they are
            // is kept before the first event is asked for.
            place.state = Some(page.state.clone());
            for href in &wanted {
                place.note(href, incremental);
            }
            if !wanted.is_empty() {
                save(db, calendar, &place, Vec::new(), Vec::new()).await?;
            }
        }
        for hrefs in wanted.chunks(BATCH) {
            if reading.is_over() {
                break;
            }
            let answers = reading.events(hrefs).await?;
            let mut events = Vec::new();
            for (href, answer) in hrefs.iter().cloned().zip(answers) {
                match answer {
                    Ok(event) => {
                        let pending = place.pending.get(&href);
                        let news = pending.is_some_and(|pending| pending.news);
                        if event.partly {
                            place.put_off(href.clone(), None, now_ms());
                        } else {
                            place.pending.remove(&href);
                        }
                        etags.insert(href.clone(), Some(event.etag.clone()));
                        events.push((href, event, news));
                    }
                    Err(Missing::Failed(error)) => place.put_off(href, Some(error), now_ms()),
                    Err(Missing::ForGood) => {
                        place.pending.remove(&href);
                    }
                    Err(Missing::Gone) => {
                        place.pending.remove(&href);
                        place.gone.insert(href);
                    }
                    Err(Missing::Left) => {}
                }
            }
            synced.changed |= !events.is_empty();
            synced.add_new_events(save(db, calendar, &place, events, Vec::new()).await?);
        }
        let done = page.last || reading.is_over();
        // They go last of all, as an event made again by a new id takes over
        // the row of the old one.
        let mut gone = Vec::new();
        if done {
            gone.extend(std::mem::take(&mut place.gone));
            gone.retain(|href| etags.contains_key(href));
        }
        synced.changed |= !gone.is_empty();
        save(db, calendar, &place, Vec::new(), gone).await?;
        if done {
            return place.check();
        }
        state = Some(page.state);
    }
    Err(CoreError::Exchange(
        "the server kept sending calendar changes".into(),
    ))
}

/// Stores the `events` of `calendar`, each with its href and whether it is
/// news when the calendar doesn't have it yet, takes those `gone` off it, and
/// keeps the `place` its sync is at then. Returns the events that are news.
async fn save(
    db: &Db,
    calendar: &Calendar,
    place: &Place,
    events: Vec<(String, Fetched, bool)>,
    gone: Vec<String>,
) -> Result<Vec<NewEventInfo>> {
    let (account_id, calendar_id) = (calendar.account_id, calendar.id);
    let token = serde_json::to_string(place)?;
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let mut new = Vec::new();
        for (href, event, news) in &events {
            let parsed = parse_ics_on(&event.ics, false);
            let Some(master) = parsed
                .iter()
                .find(|event| event.recurrence_id_ms.is_none())
                .or_else(|| parsed.first())
            else {
                continue;
            };
            let upsert = if event.lone {
                repo::calendar::lone_occurrences::upsert
            } else {
                repo::calendar::upsert_remote
            };
            let inserted = upsert(
                &tx,
                account_id,
                calendar_id,
                href,
                &event.etag,
                &event.ics,
                master,
            )?;
            if inserted && *news {
                new.push(NewEventInfo {
                    summary: master.summary.clone(),
                    starts_at: master.starts_at_ms,
                    all_day: master.all_day,
                });
            }
        }
        for href in &gone {
            repo::calendar::delete_by_href(&tx, calendar_id, href)?;
        }
        repo::caldav::set_sync_state(&tx, calendar_id, None, Some(&token), now_ms())?;
        tx.commit()?;
        Ok(new)
    })
    .await
}

/// An event read to be stored.
struct Fetched {
    /// Its change key, unless it was read in part.
    etag: String,
    ics: String,
    /// It is an occurrence without its series.
    lone: bool,
    /// The server failed at some of it.
    partly: bool,
}

/// What came of asking for something.
type Found<T> = std::result::Result<T, Missing>;

/// Why something asked for didn't come.
#[derive(Debug)]
enum Missing {
    /// It is no longer in the folder.
    Gone,
    /// It is no event of its own, or can't be read, whenever it is asked for.
    ForGood,
    /// The server failed at it, with this error.
    Failed(String),
    /// The server failed at too much before the rest of it could be read.
    Left,
}

/// Reads events for one sync of a calendar.
struct Reading<'a> {
    client: &'a Client,
    me: &'a Me<'a>,
    /// The id of the calendar's folder.
    folder: &'a str,
    /// How often the server failed at an event, or at a part of one.
    failures: usize,
}

impl Reading<'_> {
    /// Whether the server failed at too much to be asked for more.
    fn is_over(&self) -> bool {
        self.failures >= MAX_FAILURES
    }

    /// The events `hrefs` of one request as iCalendar, in that order.
    async fn events(&mut self, hrefs: &[String]) -> Result<Vec<Found<Fetched>>> {
        let mut items = self.items(hrefs).await?;
        self.read_zone_rules(hrefs, &mut items).await?;
        let mut events = Vec::with_capacity(items.len());
        for item in items {
            events.push(match item {
                Ok((item, partly)) => self.event(item, partly).await?,
                Err(missing) => Err(missing),
            });
        }
        Ok(events)
    }

    /// The event that `item` is, read `partly`.
    async fn event(&mut self, item: CalendarItem, partly: bool) -> Result<Found<Fetched>> {
        // One moved to Deleted Items may keep its id, and its change key
        // too ("Deleting items by using EWS in Exchange").
        if item
            .folder
            .as_deref()
            .is_some_and(|folder| folder != self.folder)
        {
            return Ok(Err(Missing::Gone));
        }
        // A folder's changes name masters and events of their own, among
        // them occurrences without their series, whose id has their day. The
        // others come with their master.
        if item.day.is_none() && matches!(item.kind, ItemType::Occurrence | ItemType::Exception) {
            return Ok(Err(Missing::ForGood));
        }
        if item.kind == ItemType::RecurringMaster && item.recurrence.is_none() {
            tracing::warn!("Exchange: a series' pattern couldn't be read");
        }
        if self.is_over() && !item.modified.is_empty() {
            return Ok(Err(Missing::Left));
        }
        let (exceptions, failed) = self.exceptions(&item).await?;
        let Some(ics) = icalendar(&item, &exceptions, self.me) else {
            return Ok(Err(Missing::ForGood));
        };
        let partly = partly || failed;
        Ok(Ok(Fetched {
            lone: lone_day(&item).is_some(),
            etag: item.key.filter(|_| !partly).unwrap_or_default(),
            ics,
            partly,
        }))
    }

    /// What the calendar items `ids` of one request say, in that order, each
    /// with whether the server failed at some of it. One that can't be read
    /// with its description is read without it.
    async fn items(&mut self, ids: &[String]) -> Result<Vec<Found<(CalendarItem, bool)>>> {
        let mut items = Vec::with_capacity(ids.len());
        let mut undescribed = Vec::new();
        for (id, answer) in ids.iter().zip(self.client.calendar_items(ids, true).await?) {
            let item = match answer {
                Ok(item) => Ok((item, false)),
                Err(problem) => Err(self.missing(problem)?),
            };
            if matches!(item, Err(Missing::ForGood | Missing::Failed(_))) {
                undescribed.push(id.clone());
            }
            items.push(item);
        }
        if undescribed.is_empty() {
            return Ok(items);
        }
        let mut answers = self
            .client
            .calendar_items(&undescribed, false)
            .await?
            .into_iter();
        for item in &mut items {
            let failed = match item {
                Err(Missing::ForGood) => false,
                Err(Missing::Failed(_)) => true,
                _ => continue,
            };
            let Some(answer) = answers.next() else { break };
            *item = match answer {
                Ok(item) => Ok((item, failed)),
                Err(problem) => Err(self.missing(problem)?),
            };
        }
        Ok(items)
    }

    /// Reads the rules of the time zones that no id names, for the `items`
    /// of `hrefs` whose days follow from their zone: a series repeats on its
    /// clock, the one of an occurrence without its series has it start on
    /// its day there, and an all-day event starts at its midnight.
    async fn read_zone_rules(
        &mut self,
        hrefs: &[String],
        items: &mut [Found<(CalendarItem, bool)>],
    ) -> Result<()> {
        let (ids, unnamed): (Vec<String>, Vec<_>) = hrefs
            .iter()
            .zip(items)
            .filter_map(|(href, item)| Some((href.clone(), item.as_mut().ok()?)))
            .filter(|(_, (item, _))| {
                (item.all_day || item.kind == ItemType::RecurringMaster || item.day.is_some())
                    && item
                        .time_zone
                        .as_deref()
                        .and_then(time_zone::named)
                        .is_none()
            })
            .unzip();
        if ids.is_empty() {
            return Ok(());
        }
        let answers = self.client.zone_rules(&ids).await?;
        for ((item, partly), answer) in unnamed.into_iter().zip(answers) {
            match answer {
                Ok(rules) => item.zone_rules = rules,
                Err(problem) => *partly |= matches!(self.missing(problem)?, Missing::Failed(_)),
            }
        }
        Ok(())
    }

    /// What the occurrences of the series `master` changed on their own say,
    /// by id, and whether the server failed at some of it. One gone or
    /// unreadable keeps the times its master gives it.
    async fn exceptions(
        &mut self,
        master: &CalendarItem,
    ) -> Result<(HashMap<String, CalendarItem>, bool)> {
        let ids: Vec<String> = master
            .modified
            .iter()
            .map(|occurrence| occurrence.id.clone())
            .collect();
        let mut exceptions = HashMap::new();
        let mut failed = false;
        // The server's failures at other events don't cut this one short.
        let before = self.failures;
        for batch in ids.chunks(BATCH) {
            if self.failures - before >= MAX_FAILURES {
                return Ok((exceptions, true));
            }
            for (id, answer) in batch.iter().zip(self.items(batch).await?) {
                match answer {
                    Ok((exception, partly)) => {
                        failed |= partly;
                        exceptions.insert(id.clone(), exception);
                    }
                    Err(missing) => failed |= matches!(missing, Missing::Failed(_)),
                }
            }
        }
        Ok((exceptions, failed))
    }

    /// What the `problem` with an item means for it, unless it goes for
    /// every item, as when the server asks to wait.
    fn missing(&mut self, problem: Problem) -> Result<Missing> {
        let code = problem.code();
        if code == ITEM_NOT_FOUND {
            return Ok(Missing::Gone);
        }
        if UNREADABLE.contains(&code) {
            tracing::warn!(code, "Exchange: an event's properties couldn't be read");
            return Ok(Missing::ForGood);
        }
        match self.client.error(problem) {
            CoreError::Exchange(error) => {
                tracing::warn!(%error, "Exchange: an event couldn't be read this time");
                self.failures += 1;
                Ok(Missing::Failed(error))
            }
            error => Err(error),
        }
    }
}

/// The iCalendar of an event, with the occurrences of a series changed on
/// their own. None for one without times, which Exchange always gives.
fn icalendar(
    item: &CalendarItem,
    exceptions: &HashMap<String, CalendarItem>,
    me: &Me<'_>,
) -> Option<String> {
    let event = event(item, exceptions, me)?;
    match crate::jscalendar::to_icalendar(&event) {
        Ok(ics) => Some(match lone_id(item) {
            Some(id) => lone_occurrence::own(&ics, &id),
            None => ics,
        }),
        Err(error) => {
            tracing::warn!(%error, "Exchange: an event couldn't be written as iCalendar");
            None
        }
    }
}

/// The clock an event's times are told on: its time zone's, or UTC for
/// one this app doesn't know, and dates alone for an all-day event.
struct Clock {
    all_day: bool,
    /// The IANA name of its zone.
    name: String,
    zone: TimeZone,
    /// It is the event's, not UTC in its place.
    known: bool,
}

impl Clock {
    fn of(item: &CalendarItem) -> Self {
        let found = item
            .time_zone
            .as_deref()
            .and_then(time_zone::named)
            .or_else(|| item.zone_rules.as_ref()?.zone(item.start_ms?));
        let known = found.is_some();
        let (name, zone) = found.unwrap_or_else(|| ("Etc/UTC".into(), TimeZone::UTC));
        Self {
            all_day: item.all_day,
            name,
            zone,
            known,
        }
    }

    /// When `ms` is on this clock. For an all-day event, the midnight that
    /// starts its day: Exchange keeps it from midnight to midnight in the
    /// zone it was made in, which is the nearest midnight on this clock.
    fn local(&self, ms: i64) -> Option<NaiveDateTime> {
        let wall = iana_wall(&self.zone, ms)?;
        if !self.all_day {
            return Some(wall);
        }
        let day = wall.checked_add_signed(chrono::Duration::hours(12))?.date();
        Some(day.and_time(NaiveTime::MIN))
    }

    /// How long something from `start` to `end` lasts: whole days for an
    /// all-day event, at least one, otherwise the exact time between them.
    fn duration(&self, start: i64, end: i64) -> Option<String> {
        if self.all_day {
            let days = (self.local(end)? - self.local(start)?).num_days().max(1);
            return Some(format!("P{days}D"));
        }
        Some(exact(end.saturating_sub(start).max(0) / 1_000))
    }

    /// When the series of `item`, its occurrence on `day` alone, has it
    /// start, as Exchange tells others ([MS-OXCICAL] 2.1.3.1.1.20.20): when
    /// its invitation said, or else on that day at the time of the series,
    /// or at its own when Exchange kept neither. For an all-day event it is
    /// that day. The name of its time zone comes with it. In one this app
    /// doesn't know, what the invitation said is in UTC, and the rest stands
    /// without a zone.
    fn original(
        &self,
        item: &CalendarItem,
        day: NaiveDate,
    ) -> Option<(NaiveDateTime, Option<&str>)> {
        if self.all_day {
            return Some((day.and_time(NaiveTime::MIN), None));
        }
        if let Some(said) = item.replaced_ms {
            return Some((self.local(said)?, Some(&self.name)));
        }
        if !self.known {
            return Some((day.and_time(item.series_time.unwrap_or_default()), None));
        }
        let time = item
            .series_time
            .or_else(|| Some(self.local(item.start_ms?)?.time()))?;
        Some((day.and_time(time), Some(&self.name)))
    }

    /// The days that something with hours of its own is on: the midnight
    /// that starts the first, and how many there are.
    fn days(&self, start: i64, end: i64) -> Option<(NaiveDateTime, String)> {
        let first = iana_wall(&self.zone, start)?.date();
        let last = iana_wall(&self.zone, end.saturating_sub(1).max(start))?.date();
        let days = (last - first).num_days() + 1;
        Some((first.and_time(NaiveTime::MIN), format!("P{days}D")))
    }
}

/// A JSCalendar duration of `seconds`, in hours, minutes and seconds.
fn exact(seconds: i64) -> String {
    if seconds == 0 {
        return "PT0S".into();
    }
    let (hours, minutes, seconds) = (seconds / 3_600, seconds / 60 % 60, seconds % 60);
    let mut text = String::from("PT");
    for (amount, unit) in [(hours, 'H'), (minutes, 'M'), (seconds, 'S')] {
        if amount > 0 {
            text.push_str(&format!("{amount}{unit}"));
        }
    }
    text
}

/// A JSCalendar LocalDateTime.
fn local_text(at: NaiveDateTime) -> String {
    at.format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// The UID of an event: the one its invitation carried, as Exchange keeps
/// it in the meeting's global id, or Exchange's own, which is that id in
/// hexadecimal ([MS-OXCICAL] 2.1.3.1.1.20.26). Meeting invitations stored
/// from mail carry the same, so the calendar's copy takes their place.
fn uid(item: &CalendarItem) -> String {
    if let Some(id) = item.global_object_id.as_deref().filter(|id| id.len() >= 40) {
        return crate::graphcal::series_uid(&crate::graphcal::hex(id));
    }
    item.uid
        .clone()
        .filter(|uid| !uid.trim().is_empty())
        .unwrap_or_else(|| item.id.clone())
}

/// The day in its series of an item that is an occurrence without it.
fn lone_day(item: &CalendarItem) -> Option<NaiveDate> {
    item.day.filter(|_| item.kind != ItemType::RecurringMaster)
}

/// The id of an item that is an occurrence without its series.
fn lone_id(item: &CalendarItem) -> Option<String> {
    Some(lone_occurrence::id(&uid(item), lone_day(item)?))
}

/// The JSCalendar Event of an item, a series with its overrides. An
/// occurrence without its series is one with a recurrence id.
fn event(
    item: &CalendarItem,
    exceptions: &HashMap<String, CalendarItem>,
    me: &Me<'_>,
) -> Option<Map<String, Value>> {
    let clock = Clock::of(item);
    let (start_ms, end_ms) = (item.start_ms?, item.end_ms?);
    let start = clock.local(start_ms)?;
    let duration = clock.duration(start_ms, end_ms)?;
    let uid = uid(item);
    let mut event = Map::new();
    event.insert("@type".into(), "Event".into());
    event.insert("uid".into(), uid.clone().into());
    if let Some(day) = lone_day(item) {
        let (original, zone) = clock.original(item, day)?;
        event.insert("recurrenceId".into(), local_text(original).into());
        if let Some(zone) = zone {
            event.insert("recurrenceIdTimeZone".into(), zone.into());
        }
    }
    event.insert("start".into(), local_text(start).into());
    event.insert("duration".into(), duration.clone().into());
    if clock.all_day {
        event.insert("showWithoutTime".into(), true.into());
    } else {
        event.insert("timeZone".into(), clock.name.clone().into());
    }
    if let Some(sequence) = item.sequence.filter(|sequence| *sequence > 0) {
        event.insert("sequence".into(), sequence.into());
    }
    match item.sensitivity {
        Sensitivity::Private => {
            event.insert("privacy".into(), "private".into());
        }
        Sensitivity::Confidential => {
            event.insert("privacy".into(), "secret".into());
        }
        Sensitivity::Normal | Sensitivity::Personal => {}
    }
    if let Some(organizer) = item.organizer.as_ref().filter(|_| item.meeting) {
        event.insert(
            "organizerCalendarAddress".into(),
            calendar_address(organizer).into(),
        );
    }
    let details = details(item, &lone_id(item).unwrap_or_else(|| uid.clone()), me);
    event.extend(details.clone());
    if item.kind == ItemType::RecurringMaster
        && let Some(recurrence) = &item.recurrence
    {
        event.insert(
            "recurrenceRule".into(),
            Value::Object(rule(recurrence, &clock)),
        );
        let series = Series {
            clock: &clock,
            start,
            duration: &duration,
            details: &details,
            uid: &uid,
        };
        let overrides = series.overrides(item, exceptions, me);
        if !overrides.is_empty() {
            event.insert("recurrenceOverrides".into(), Value::Object(overrides));
        }
    }
    Some(event)
}

/// The members of an event that an occurrence may change on its own.
const DETAILS: [&str; 8] = [
    "title",
    "description",
    "locations",
    "keywords",
    "freeBusyStatus",
    "status",
    "alerts",
    "participants",
];

/// `text` as iCalendar can carry it, which has no control characters but
/// line feeds and tabs (RFC 5545 section 3.3.11): those that break lines
/// as line feeds, without the others. None when that leaves nothing.
fn plain(text: &str) -> Option<String> {
    let mut plain = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{b}', '\u{c}'], "\n");
    plain.retain(|character| !character.is_control() || matches!(character, '\n' | '\t'));
    Some(plain.trim().to_owned()).filter(|plain| !plain.is_empty())
}

/// What an event says beyond its times, in the members of [`DETAILS`].
fn details(item: &CalendarItem, uid: &str, me: &Me<'_>) -> Map<String, Value> {
    let mut details = Map::new();
    if let Some(title) = item.subject.as_deref().and_then(plain) {
        details.insert("title".into(), title.into());
    }
    if let Some(description) = item.body.as_deref().and_then(plain) {
        details.insert("description".into(), description.into());
    }
    if let Some(name) = item.location.as_deref().and_then(plain) {
        details.insert(
            "locations".into(),
            json!({ uuid5(&name): {"@type": "Location", "name": name} }),
        );
    }
    let keywords: Map<String, Value> = item
        .categories
        .iter()
        .filter_map(|category| Some((plain(category)?, Value::Bool(true))))
        .collect();
    if !keywords.is_empty() {
        details.insert("keywords".into(), Value::Object(keywords));
    }
    if item.free {
        details.insert("freeBusyStatus".into(), "free".into());
    }
    if item.cancelled {
        details.insert("status".into(), "cancelled".into());
    }
    if let Some(minutes) = item.reminder.filter(|minutes| *minutes >= 0) {
        let offset = match minutes {
            0 => "PT0S".to_owned(),
            minutes => format!("-PT{minutes}M"),
        };
        details.insert(
            "alerts".into(),
            json!({ uuid5(&format!("{uid}/reminder")): {
                "@type": "Alert",
                "trigger": {"@type": "OffsetTrigger", "offset": offset},
                "action": "display",
            }}),
        );
    }
    let participants = participants(item, me);
    if !participants.is_empty() {
        details.insert("participants".into(), Value::Object(participants));
    }
    details
}

fn calendar_address(address: &Address) -> String {
    format!("mailto:{}", address.email.trim())
}

/// The people of a meeting: its organizer, its guests, and the user, who
/// answers it as Exchange keeps their answer. A copy of a meeting that
/// isn't the organizer's says nothing of the other guests' answers.
fn participants(item: &CalendarItem, me: &Me<'_>) -> Map<String, Value> {
    if !item.meeting {
        return Map::new();
    }
    let mut people: Vec<(String, Map<String, Value>)> = Vec::new();
    if let Some(organizer) = &item.organizer {
        add_role(person(&mut people, organizer), "owner");
    }
    let mut answered = false;
    for attendee in &item.attendees {
        let mine = me.is(&attendee.address.email);
        let person = person(&mut people, &attendee.address);
        add_role(
            person,
            match attendee.role {
                Role::Required => "required",
                Role::Optional => "optional",
                Role::Resource => "informational",
            },
        );
        if attendee.role == Role::Resource {
            person.insert("kind".into(), "resource".into());
        }
        let answer = if mine {
            answered = true;
            item.my_response
        } else {
            attendee.response
        };
        if let Some(status) = answer.and_then(status) {
            person.insert("participationStatus".into(), status.into());
        }
    }
    // A meeting the user was invited to by a group, whose own address the
    // guest list lacks: they answer it all the same.
    let organizing = item.my_response == Some(Response::Organizer)
        || item
            .organizer
            .as_ref()
            .is_some_and(|organizer| me.is(&organizer.email));
    if !answered && !organizing && !me.email.trim().is_empty() {
        let address = Address {
            name: None,
            email: me.email.trim().to_owned(),
        };
        let person = person(&mut people, &address);
        add_role(person, "required");
        if let Some(status) = item.my_response.and_then(status) {
            person.insert("participationStatus".into(), status.into());
        }
    }
    people
        .into_iter()
        .map(|(_, person)| {
            let key = person
                .get("calendarAddress")
                .and_then(Value::as_str)
                .map(uuid5)
                .unwrap_or_default();
            (key, Value::Object(person))
        })
        .collect()
}

/// The participant of `address` among `people`, added when it isn't yet.
fn person<'a>(
    people: &'a mut Vec<(String, Map<String, Value>)>,
    address: &Address,
) -> &'a mut Map<String, Value> {
    let email = address.email.trim().to_ascii_lowercase();
    let at = match people.iter().position(|(known, _)| *known == email) {
        Some(at) => at,
        None => {
            let mut person = Map::new();
            person.insert("@type".into(), "Participant".into());
            person.insert("calendarAddress".into(), calendar_address(address).into());
            if let Some(name) = address.name.as_deref().and_then(plain) {
                person.insert("name".into(), name.into());
            }
            people.push((email, person));
            people.len() - 1
        }
    };
    &mut people[at].1
}

fn add_role(person: &mut Map<String, Value>, role: &str) {
    if let Value::Object(roles) = person
        .entry("roles")
        .or_insert_with(|| Value::Object(Map::new()))
    {
        roles.insert(role.into(), true.into());
    }
}

/// The participation status an answer is. The answers a copy of a meeting
/// doesn't know are none.
fn status(response: Response) -> Option<&'static str> {
    match response {
        Response::Accept => Some("accepted"),
        Response::Tentative => Some("tentative"),
        Response::Decline => Some("declined"),
        Response::NoResponseReceived => Some("needs-action"),
        Response::Unknown | Response::Organizer => None,
    }
}

/// The recurrence rule of a pattern ([MS-OXWSCDATA] 2.2.7.1), for a series
/// that starts at its first occurrence, as Exchange has the master start.
fn rule(recurrence: &Recurrence, clock: &Clock) -> Map<String, Value> {
    let mut rule = Map::new();
    let (frequency, interval) = match &recurrence.pattern {
        Pattern::Daily { interval } => ("daily", *interval),
        Pattern::Weekly { interval, .. } => ("weekly", *interval),
        Pattern::AbsoluteMonthly { interval, .. } | Pattern::RelativeMonthly { interval, .. } => {
            ("monthly", *interval)
        }
        Pattern::AbsoluteYearly { .. } | Pattern::RelativeYearly { .. } => ("yearly", 1),
    };
    rule.insert("frequency".into(), frequency.into());
    if interval > 1 {
        rule.insert("interval".into(), interval.into());
    }
    match &recurrence.pattern {
        Pattern::Daily { .. } => {}
        Pattern::Weekly {
            interval,
            days,
            first_day,
        } => {
            let days: Vec<Value> = days.iter().map(|day| json!({"day": code(*day)})).collect();
            rule.insert("byDay".into(), days.into());
            // The first day of the week tells which weeks count.
            if *interval > 1
                && let Some(first_day) = first_day
            {
                rule.insert("firstDayOfWeek".into(), code(*first_day).into());
            }
        }
        Pattern::AbsoluteMonthly { day, .. } => month_day(&mut rule, *day),
        Pattern::RelativeMonthly { days, index, .. } => nth_day(&mut rule, *days, *index),
        Pattern::AbsoluteYearly { month, day } => {
            rule.insert("byMonth".into(), json!([month.to_string()]));
            month_day(&mut rule, *day);
        }
        Pattern::RelativeYearly { month, days, index } => {
            rule.insert("byMonth".into(), json!([month.to_string()]));
            nth_day(&mut rule, *days, *index);
        }
    }
    match recurrence.end {
        End::Never => {}
        End::After(count) => {
            rule.insert("count".into(), count.into());
        }
        // The date of the last occurrence, which ends the day.
        End::On(date) => {
            let time = if clock.all_day {
                NaiveTime::MIN
            } else {
                NaiveTime::from_hms_opt(23, 59, 59).unwrap_or(NaiveTime::MIN)
            };
            rule.insert("until".into(), local_text(date.and_time(time)).into());
        }
    }
    rule
}

/// A day of the month, which past the end of a month means its last day:
/// the last of the days up to it that the month has.
fn month_day(rule: &mut Map<String, Value>, day: u32) {
    match day {
        ..=28 => {
            rule.insert("byMonthDay".into(), json!([day]));
        }
        31.. => {
            rule.insert("byMonthDay".into(), json!([-1]));
        }
        _ => {
            rule.insert("byMonthDay".into(), json!((28..=day).collect::<Vec<_>>()));
            rule.insert("bySetPosition".into(), json!([-1]));
        }
    }
}

/// The `index`th of `days` in the month, or in the month a yearly rule
/// names.
fn nth_day(rule: &mut Map<String, Value>, days: Days, index: Index) {
    match days {
        Days::One(day) => {
            rule.insert(
                "byDay".into(),
                json!([{"day": code(day), "nthOfPeriod": index.position()}]),
            );
        }
        days => {
            let days: Vec<Value> = days
                .days()
                .into_iter()
                .map(|day| json!({"day": code(day)}))
                .collect();
            rule.insert("byDay".into(), days.into());
            rule.insert("bySetPosition".into(), json!([index.position()]));
        }
    }
}

fn code(day: Day) -> &'static str {
    match day {
        Day::Sunday => "su",
        Day::Monday => "mo",
        Day::Tuesday => "tu",
        Day::Wednesday => "we",
        Day::Thursday => "th",
        Day::Friday => "fr",
        Day::Saturday => "sa",
    }
}

/// A series as its overrides see it.
struct Series<'a> {
    clock: &'a Clock,
    /// When its first occurrence starts.
    start: NaiveDateTime,
    duration: &'a str,
    details: &'a Map<String, Value>,
    uid: &'a str,
}

impl Series<'_> {
    /// The recurrence id of the occurrence the pattern starts at `ms`: its
    /// day at the time of the series, as the rule makes it.
    fn key(&self, ms: i64) -> Option<String> {
        let day = self.clock.local(ms)?.date();
        Some(local_text(day.and_time(self.start.time())))
    }

    /// The occurrences deleted from the series, and those changed on their
    /// own with what changed, by recurrence id.
    fn overrides(
        &self,
        master: &CalendarItem,
        exceptions: &HashMap<String, CalendarItem>,
        me: &Me<'_>,
    ) -> Map<String, Value> {
        let mut overrides = Map::new();
        for deleted in &master.deleted {
            if let Some(key) = self.key(*deleted) {
                overrides.insert(key, json!({"excluded": true}));
            }
        }
        for occurrence in &master.modified {
            let exception = exceptions.get(&occurrence.id);
            let original = exception
                .and_then(|exception| exception.original_start_ms)
                .unwrap_or(occurrence.original_start_ms);
            let Some(key) = self.key(original) else {
                continue;
            };
            let start = exception
                .and_then(|exception| exception.start_ms)
                .or(occurrence.start_ms);
            let end = exception
                .and_then(|exception| exception.end_ms)
                .or(occurrence.end_ms);
            // An all-day series shows by its days, also where an occurrence
            // was given hours.
            let hours = self.clock.all_day && exception.is_some_and(|exception| !exception.all_day);
            let times = start.zip(end).and_then(|(start, end)| {
                if hours {
                    return self.clock.days(start, end);
                }
                Some((self.clock.local(start)?, self.clock.duration(start, end)?))
            });
            let mut patch = Map::new();
            if let Some((start, duration)) = times {
                let start = local_text(start);
                if start != key {
                    patch.insert("start".into(), start.into());
                }
                if duration != self.duration {
                    patch.insert("duration".into(), duration.into());
                }
            }
            if let Some(exception) = exception {
                let details = details(exception, self.uid, me);
                for member in DETAILS {
                    let (before, after) = (self.details.get(member), details.get(member));
                    if before != after {
                        patch.insert(member.into(), after.cloned().unwrap_or(Value::Null));
                    }
                }
            }
            // One changed in nothing this app shows is as the rule makes it.
            if patch.is_empty() {
                overrides.remove(&key);
                continue;
            }
            overrides.insert(key, Value::Object(patch));
        }
        overrides
    }
}

/// What [`keep`] did with the account's connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kept {
    /// Nothing, as it was there.
    AsWas,
    /// Nothing, but its last sign-in failed.
    SignedOut,
    /// It was made.
    Made,
}

/// Keeps the calendar connection of the Exchange account `config` after a
/// pass of its mail. Its calendars are in the mailbox the mail comes from,
/// so the connection comes with the account's first pass and goes with the
/// account. One the user paused stays paused, and one whose sign-in failed
/// tries again now, as mail just signed in.
pub(crate) async fn keep(ctx: &SyncCtx, config: &AccountConfig) {
    let (account_id, base_url) = (config.id, config.ews_url.clone());
    let outcome = async {
        if let Some(kept) = ctx
            .calendar_db
            .read(move |conn| kept(conn, account_id))
            .await?
        {
            return Ok(kept);
        }
        ctx.calendar_db
            .write(move |conn| make(conn, account_id, &base_url))
            .await
    }
    .await;
    match outcome {
        Ok(Kept::AsWas) => {}
        Ok(Kept::SignedOut) => ctx.calendars.nudge(Some(account_id)).await,
        Ok(Kept::Made) => {
            ctx.calendars.refresh(account_id).await;
            ctx.calendars.nudge(Some(account_id)).await;
            ctx.bus.emit(CoreEvent::CalendarUpdated { account_id });
        }
        Err(error) => {
            tracing::warn!(account_id, %error, "Exchange calendars could not be kept");
        }
    }
}

/// What [`keep`] does with the account's connection when it is there.
fn kept(conn: &Connection, account_id: i64) -> Result<Option<Kept>> {
    let connection =
        repo::caldav::provider_connection(conn, account_id, CalendarConnectionKind::Exchange)?;
    Ok(connection.map(|connection| {
        let signed_out = connection.last_error.as_deref() == Some(CoreError::NeedsReauth.code());
        if connection.enabled && signed_out {
            Kept::SignedOut
        } else {
            Kept::AsWas
        }
    }))
}

/// Makes the account's connection, unless it is there.
pub(crate) fn make(conn: &Connection, account_id: i64, base_url: &str) -> Result<Kept> {
    if let Some(kept) = kept(conn, account_id)? {
        return Ok(kept);
    }
    repo::caldav::insert_connection(
        conn,
        &ConnectionConfig {
            id: 0,
            account_id,
            kind: CalendarConnectionKind::Exchange,
            base_url: base_url.to_owned(),
            username: String::new(),
            principal_url: None,
            home_set_url: None,
            enabled: true,
            last_error: None,
        },
    )?;
    Ok(Kept::Made)
}

#[cfg(test)]
#[path = "exchangecal_tests.rs"]
mod tests;
