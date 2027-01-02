//! Microsoft 365 calendar sync over Graph. Outlook.com and Microsoft 365
//! expose no CalDAV endpoint, so Microsoft accounts sync their calendar via
//! the Graph API instead: push local dirty rows first (create/patch/delete),
//! then an incremental calendarView delta pull per enabled calendar, sharing
//! the CalDAV task loop, tables and event bus.
//!
//! calendarView expands recurring series into occurrences server-side, so
//! each occurrence is stored as its own row (rrule stays NULL and the local
//! expander skips them). Locally authored series retain their master as the
//! edit target; materialized instances supply their real times and fields.
//! The delta link is
//! kept in the calendar's `sync_token` column, and the end of the window it is
//! for in `ctag`. The window moves on as time passes (see [`sync_calendar`]);
//! a `410 Gone` restarts from a fresh one.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::caldav::gone_dates::tell_deleted;
use crate::caldav::push::{push_failure, sync_failure};
use crate::caldav::route::PendingPush;
use crate::caldav::sync::Synced;
use crate::caldav::task::QueuedAcknowledgement;
use crate::calendar::editor::event_copy as graph_event_copy;
use crate::calendar::windows_zones::{graph_time_zone, older_zone};
use crate::calendar::{IcsAttendee, IcsEvent, meeting_link_in, own_meeting_link};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::calendar::{EditedFields, SyncRow};
use crate::db::repo::event_reminders::OutlookReminder;
use crate::error::{CoreError, Result};
use crate::events::{EventBus, NewEventInfo};
use crate::graph::{self, ReminderSignal};
use crate::models::{Calendar, now_ms};
use crate::net::proxy::Owner;

const DAY_MS: i64 = 86_400_000;
/// The delta link keeps the window it was made for: 90 days back and about
/// 13 months ahead at that time. With less than a year left ahead a new one
/// begins, about once a month.
const WINDOW_PAST_MS: i64 = 90 * DAY_MS;
const WINDOW_FUTURE_MS: i64 = 400 * DAY_MS;
const WINDOW_LEFT_MS: i64 = 365 * DAY_MS;
const MAX_GRAPH_DELTA_PAGES: usize = 1_000;
const MAX_NEW_EVENT_NOTIFICATIONS: usize = 1_000;

/// One Microsoft connection's cycle, mirroring
/// `caldav::sync::sync_connection`: its routed local changes first, so the
/// pull sees (and agrees with) their results, then every enabled calendar.
pub async fn sync_connection(
    db: &Db,
    bus: &EventBus,
    token: &str,
    account_id: i64,
    connection_id: i64,
    pushes: &[PendingPush],
) -> Result<Synced> {
    let owner = Owner::Account(account_id);
    let (pushed, push_error) = push_routed(db, owner, token, pushes).await?;

    let calendars = db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection_id))
        .await?;
    let mut synced = Synced {
        changed: pushed,
        calendar_error: push_error,
        ..Synced::default()
    };
    for cal in calendars.into_iter().filter(|c| c.enabled) {
        let mut kept = false;
        let pulled = sync_calendar(db, bus, token, account_id, cal.id, &cal.url, pushes).await;
        let result = pulled.and_then(|pulled| {
            synced.changed |= pulled.changed;
            synced.add_new_events(pulled.new_events);
            kept = pulled.renewed.is_err();
            pulled.renewed
        });
        match result {
            Ok(()) => {}
            // What came before the new window counts all the same.
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::Offline
                | CoreError::RateLimited { .. }),
            ) if kept => {
                synced.calendar_error = Some(crate::caldav::task::error_text(&error));
                synced.stopped = Some(error);
                break;
            }
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::Offline
                | CoreError::RateLimited { .. }),
            ) => return Err(error),
            Err(e) => {
                tracing::warn!(
                    calendar_id = cal.id,
                    error = %e,
                    "graph calendar sync failed"
                );
                let name = cal.display_name.as_deref();
                synced
                    .calendar_error
                    .get_or_insert_with(|| sync_failure(name, &e));
            }
        }
    }
    Ok(synced)
}

/// Take over the names and colors the connection's calendars have in Outlook now.
/// Whether any changed here.
pub(crate) async fn take_names_and_colors(
    db: &Db,
    token: &str,
    account_id: i64,
    connection_id: i64,
) -> Result<bool> {
    let listed = graph::list_calendars(Owner::Account(account_id), token).await?;
    db.write(move |conn| {
        let mut changed = false;
        for calendar in repo::caldav::connection_calendars(conn, connection_id)? {
            let Some(there) = listed.iter().find(|there| there.id == calendar.url) else {
                continue;
            };
            changed |= repo::caldav::take_server_name(conn, calendar.id, there.name.as_deref())?;
            let color = there.hex_color.as_deref();
            changed |= repo::caldav::take_server_color(conn, calendar.id, color)?;
        }
        Ok(changed)
    })
    .await
}

/// Push the changes routed to this connection via Graph. Updates are
/// unconditional PATCHes (Graph offers no If-Match on delegated events) of
/// the fields edited here, so a field changed in Outlook meanwhile keeps
/// Outlook's change unless it was edited here too; the next pull reconciles
/// the row.
async fn push_routed(
    db: &Db,
    owner: Owner,
    token: &str,
    pushes: &[PendingPush],
) -> Result<(bool, Option<String>)> {
    let mut any = false;
    let mut error = None;
    for push in pushes {
        match push_row(db, owner, token, push).await {
            Ok(()) => any = true,
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::Offline
                | CoreError::RateLimited { .. }),
            ) => return Err(error),
            Err(e) => {
                tracing::warn!(
                    event_id = push.row.event.id,
                    error = %e,
                    "graph push of an event failed"
                );
                error.get_or_insert_with(|| push_failure(push, &e.to_string()));
            }
        }
    }
    Ok((any, error))
}

async fn push_row(db: &Db, owner: Owner, token: &str, push: &PendingPush) -> Result<()> {
    let row = &push.row;
    let event_id = row.event.id;
    if row.deleted {
        if let Some(href) = &row.caldav_href {
            // Since the round began, another row may have become this event.
            let now = db
                .read(move |conn| repo::calendar::sync_row_for(conn, event_id))
                .await?;
            if !now.is_some_and(|now| now.deleted) {
                return Ok(());
            }
            graph::delete_calendar_event(owner, token, href).await?;
        }
        let href = row.caldav_href.clone();
        let calendar_id = push.calendar.id;
        db.write(move |conn| {
            if let Some(href) = href {
                repo::calendar::delete_by_href(conn, calendar_id, &href)?;
            }
            repo::calendar::deleted_on_server(conn, event_id)
        })
        .await?;
        return Ok(());
    }

    let calendar_id = push.calendar.id;
    let id = match &row.caldav_href {
        Some(href) => {
            // Only what was edited here, so Outlook keeps the rest as it has
            // it, such as the body's formatting, the time zone or the room.
            if !row.edited.is_empty() {
                let mut ev = graph_event(&row.event, row.edited);
                editor_fields(&mut ev, row, row.edited)?;
                ev.zone_there = zone_there(owner, token, row, href).await?;
                if ev.zone_there.is_some() && !row.edited.any(EditedFields::RECURRENCE) {
                    ev.recurrence = None;
                }
                graph::update_calendar_event(owner, token, href, &ev).await?;
            }
            href.clone()
        }
        None => {
            let mut ev = graph_event(&row.event, EditedFields::ALL);
            editor_fields(&mut ev, row, EditedFields::ALL)?;
            // A new event leaves out what it doesn't have.
            ev.location = ev.location.filter(Option::is_some);
            ev.body = ev.body.filter(|body| !body.is_empty());
            // Outlook keeps one reminder.
            ev.reminder = Some(push.reminders.first().copied());
            let raw = row.ical_raw.as_deref().unwrap_or_default();
            ev.made = Some(format!(
                "{} {} {}",
                row.ical_uid,
                row.sequence,
                crate::calendar::created(raw).unwrap_or_default()
            ));
            let id =
                graph::create_calendar_event(owner, token, Some(&push.calendar.url), &ev).await?;
            if id.is_empty() {
                return Err(CoreError::Other("graph create returned no event id".into()));
            }
            id
        }
    };
    let sequence = row.sequence;
    let raw = crate::caldav::push::build_put_body(row, None);
    // The local master is not returned by calendarView. Keep the default
    // sent on creation too, for occurrences not materialized yet.
    let carried = row.caldav_href.is_none().then(|| push.reminders.clone());
    db.write(move |conn| {
        let tx = conn.transaction()?;
        if carried.is_some() && !repo::calendar::take_place_of(&tx, event_id, calendar_id, &id)? {
            tx.commit()?;
            return Ok(());
        }
        repo::calendar::clear_dirty_set_etag(
            &tx,
            event_id,
            sequence,
            calendar_id,
            &id,
            None,
            &raw,
        )?;
        if let Some(chosen) = &carried {
            repo::event_reminders::chosen_reached_server(&tx, event_id, chosen, true)?;
        }
        tx.commit()?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Whether a new event of Outlook's can hold the event of `row` as it is.
/// It is made without the series' changed occurrences, which would show the
/// wrong days there, and Outlook doesn't know every rule.
pub(crate) fn takes(row: &SyncRow) -> bool {
    takes_copy(
        row.ical_raw.as_deref().unwrap_or_default(),
        &row.ical_uid,
        row.event.rrule.as_deref(),
        row.event.starts_at,
    )
}

/// [`takes`] of the event `uid` in the calendar `raw`.
pub(crate) fn takes_copy(raw: &str, uid: &str, rrule: Option<&str>, starts_at: i64) -> bool {
    !crate::calendar::changes_occurrences(raw)
        && crate::calendar::editor::graph_recurrence_in(
            rrule,
            starts_at,
            crate::calendar::editor::time_zone(raw, uid).as_deref(),
        )
        .is_ok()
}

/// The meeting link the body of `ev` has to have in Outlook. An event made
/// here that has it in its texts alone needs no other copy of it.
fn body_link(ev: &crate::models::CalendarEvent) -> Option<&str> {
    let link = ev.join_url.as_deref();
    if ev.is_local {
        own_meeting_link(link, ev.location.as_deref(), ev.description.as_deref())
    } else {
        link
    }
}

/// The `fields` of `ev` as Outlook takes them. A field emptied here empties
/// Outlook's.
pub(crate) fn graph_event(
    ev: &crate::models::CalendarEvent,
    fields: EditedFields,
) -> graph::GraphEvent<'_> {
    graph::GraphEvent {
        subject: fields
            .any(EditedFields::SUMMARY)
            .then(|| ev.summary.as_deref().unwrap_or_default()),
        body: fields
            .any(EditedFields::DESCRIPTION | EditedFields::JOIN_URL)
            .then(|| event_body(ev.description.as_deref(), body_link(ev))),
        location: fields.any(EditedFields::LOCATION).then(|| {
            ev.location
                .as_deref()
                .filter(|location| !location.is_empty())
        }),
        times: fields.any(EditedFields::TIMES).then(|| graph::GraphTimes {
            start_ms: ev.starts_at,
            end_ms: ev.ends_at.unwrap_or(ev.starts_at + 1_800_000),
            all_day: ev.all_day,
        }),
        attendees: fields.any(EditedFields::ATTENDEES).then(|| {
            ev.attendees
                .iter()
                .map(|a| graph::GraphAttendee {
                    email: a.email.clone(),
                    name: a.name.clone(),
                    kind: graph_attendee_kind(a),
                })
                .collect()
        }),
        reminder: None,
        ..Default::default()
    }
}

pub(crate) fn editor_fields(
    ev: &mut graph::GraphEvent<'_>,
    row: &SyncRow,
    fields: EditedFields,
) -> Result<()> {
    editor_fields_at(ev, row, fields, None)
}

/// The time zone the event of `row` is in.
fn time_zone(row: &SyncRow) -> Option<String> {
    crate::calendar::editor::time_zone(row.ical_raw.as_deref().unwrap_or_default(), &row.ical_uid)
}

/// Windows' name for the zone of `row`, when it is one that Windows has only
/// had since the autumn of 2026.
fn new_zone(row: &SyncRow) -> Option<String> {
    let zone = graph_time_zone(&time_zone(row)?).ok()?;
    older_zone(&zone).is_some().then_some(zone)
}

/// The name Outlook has for the zone of the series `row`, `href` there, when
/// that is one of the two its zone goes by (see [`older_zone`]). Its times
/// can then change without the pattern, which would have Outlook forget the
/// dates that were changed on their own.
///
/// The zone of the pattern says so, as that is what goes up with each change
/// of zone. The event's `originalStartTimeZone` is the one it was made in.
async fn zone_there(
    owner: Owner,
    token: &str,
    row: &SyncRow,
    href: &str,
) -> Result<Option<String>> {
    let Some(new) = new_zone(row) else {
        return Ok(None);
    };
    if row.event.rrule.is_none()
        || !row
            .edited
            .any(EditedFields::TIMES | EditedFields::RECURRENCE)
    {
        return Ok(None);
    }
    let there = graph::series_time_zone(owner, token, href).await?;
    Ok(there.filter(|there| {
        graph_time_zone(there)
            .is_ok_and(|there| there == new || older_zone(&new) == Some(there.as_str()))
    }))
}

fn editor_fields_at(
    ev: &mut graph::GraphEvent<'_>,
    row: &SyncRow,
    fields: EditedFields,
    occurrence: Option<i64>,
) -> Result<()> {
    let details = crate::calendar::editor::read(
        row.ical_raw.as_deref().unwrap_or_default(),
        &row.ical_uid,
        occurrence,
    );
    if fields.any(EditedFields::DESCRIPTION | EditedFields::JOIN_URL)
        && let Some(mut html) = details.html
    {
        if let Some(link) = body_link(&row.event).filter(|link| {
            !html.contains(link)
                && graph::html_meeting_link(&html).as_deref() != Some(*link)
                && !crate::mime::html_to_text(&html).contains(*link)
        }) {
            html.push_str("<p>");
            html.push_str(
                &link
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;"),
            );
            html.push_str("</p>");
        }
        ev.body = Some(html);
        ev.html = true;
    }
    if fields.any(EditedFields::CATEGORIES) {
        ev.categories = Some(details.categories);
    }
    let zone = time_zone(row);
    // Outlook may still have a series in the zone that Windows had for this
    // place before (see [`zone_there`]). It takes another one only along with
    // the pattern.
    let changes_zone = fields.any(EditedFields::TIMES)
        && occurrence.is_none()
        && details.rrule.is_some()
        && new_zone(row).is_some();
    if fields.any(EditedFields::RECURRENCE) || changes_zone {
        ev.recurrence = Some(crate::calendar::editor::graph_recurrence_in(
            details.rrule.as_deref(),
            row.event.starts_at,
            zone.as_deref(),
        )?);
    }
    if details.rrule.is_some() && fields.any(EditedFields::RECURRENCE | EditedFields::TIMES) {
        ev.time_zone = zone;
        if occurrence.is_none() {
            ev.times = Some(graph::GraphTimes {
                start_ms: row.event.starts_at,
                end_ms: row.event.ends_at.unwrap_or(row.event.starts_at + 1_800_000),
                all_day: row.event.all_day,
            });
        }
    } else if let Some(zones) = details.zones
        && details.rrule.is_none()
        && occurrence.is_none()
        && [&zones.start, &zones.end]
            .iter()
            .all(|zone| graph_time_zone(zone).is_ok())
    {
        // A zone that Outlook doesn't know leaves the event in UTC, at the
        // same moment.
        ev.time_zone = Some(zones.start);
        ev.end_time_zone = Some(zones.end);
    }
    Ok(())
}

/// How Outlook invites a guest: rooms and equipment as resources, and
/// people as required guests unless they are optional.
fn graph_attendee_kind(guest: &crate::models::EventAttendee) -> &'static str {
    let is = |value: &Option<String>, name: &str| {
        value
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(name))
    };
    if is(&guest.cutype, "RESOURCE") || is(&guest.cutype, "ROOM") {
        "resource"
    } else if is(&guest.role, "OPT-PARTICIPANT") {
        "optional"
    } else {
        "required"
    }
}

/// The body an event made here has in Outlook, as plain text: its
/// description, then its meeting link on a line of its own, as its
/// invitations have it, unless the description has the link already.
/// Outlook has no field of its own for a meeting link it didn't make, so
/// the link shows in Outlook and Teams this way, and comes back as the
/// event's meeting link ([`description_from_body`]).
pub(crate) fn event_body(description: Option<&str>, join_url: Option<&str>) -> String {
    let description = description.unwrap_or_default().trim_end();
    match join_url.filter(|url| !url.is_empty() && !description.contains(url)) {
        Some(url) if description.is_empty() => url.to_owned(),
        Some(url) => format!("{description}\n\n{url}"),
        None => description.to_owned(),
    }
}

/// An event's description from its body in Outlook: the text, without the
/// meeting link on the last line that [`event_body`] puts there, which is
/// the event's meeting link, `join_url`.
fn description_from_body(body: &str, join_url: Option<&str>) -> Option<String> {
    let text = body.trim_end();
    let text = join_url
        .and_then(|url| text.strip_suffix(url))
        .filter(|before| before.is_empty() || before.ends_with('\n'))
        .map_or(text, str::trim_end);
    (!text.is_empty()).then(|| text.to_owned())
}

fn meeting_link_in_text(ev: &graph::DeltaEvent) -> Option<String> {
    let body = ev.body.as_deref().or(ev.body_preview.as_deref());
    meeting_link_in(ev.location.as_deref(), body)
        .or_else(|| ev.editor.html.as_deref().and_then(graph::html_meeting_link))
}

/// Fill only properties the occurrence omitted. The body, its preview
/// and its HTML are different views of the same description.
fn inherit_fields(ev: &mut graph::DeltaEvent, source: &graph::DeltaEvent) {
    // Prefer a link in the occurrence's own text to a series meeting.
    if !ev.provided.meeting && source.join_url.is_some() {
        ev.join_url = meeting_link_in_text(ev).or_else(|| source.join_url.clone());
    }
    if !ev.provided.subject {
        ev.subject = source.subject.clone();
    }
    if !ev.provided.body {
        ev.body = source.body.clone();
        ev.body_preview = source.body_preview.clone();
        ev.editor.html = source.editor.html.clone();
    }
    if !ev.provided.location {
        ev.location = source.location.clone();
    }
    if !ev.provided.organizer {
        ev.organizer_email = source.organizer_email.clone();
    }
    if !ev.provided.attendees {
        ev.attendees = source.attendees.clone();
    }
    if !ev.provided.reminder {
        ev.reminder_minutes = source.reminder_minutes;
    }
    if !ev.provided.categories {
        ev.editor.categories = source.editor.categories.clone();
    }
    if !ev.provided.zones {
        ev.editor.zones.clone_from(&source.editor.zones);
    }
}

/// A later delta can send just the fields changed on one instance.
/// The row holds the guests' names and roles and Graph's reminder, while
/// the iCalendar copy holds the original HTML and categories.
fn stored_fields(row: SyncRow, reminder_minutes: Option<i64>) -> graph::DeltaEvent {
    let event = row.event;
    let editor = row
        .ical_raw
        .as_deref()
        .map(crate::calendar::editor::graph_event_details)
        .unwrap_or_default();
    let attendees = event
        .attendees
        .into_iter()
        .map(|guest| graph::DeltaAttendee {
            kind: Some(graph_attendee_kind(&guest).to_owned()),
            email: guest.email,
            name: guest.name,
            partstat: guest.partstat,
        })
        .collect();
    let mut previous = graph::DeltaEvent {
        subject: event.summary,
        body: event.description,
        location: event.location,
        organizer_email: event.organizer,
        attendees,
        join_url: event.join_url,
        reminder_minutes,
        editor,
        ..Default::default()
    };
    // Stored rows also include links discovered in text. Derive those
    // again after applying the update, in case the text was cleared.
    if previous.join_url.is_some() && previous.join_url == meeting_link_in_text(&previous) {
        previous.join_url = None;
    }
    previous
}

fn push_new_events(target: &mut Vec<NewEventInfo>, batch: Vec<NewEventInfo>) {
    let remaining = MAX_NEW_EVENT_NOTIFICATIONS.saturating_sub(target.len());
    target.extend(batch.into_iter().take(remaining));
}

/// Keep delta order for lookups and notifications. Superseding a pending
/// instance frees its payload immediately, without scanning earlier pages.
#[derive(Default)]
struct PendingOccurrences {
    events: Vec<Option<graph::DeltaEvent>>,
    by_id: HashMap<String, usize>,
    removed_before: HashMap<String, usize>,
}

impl PendingOccurrences {
    fn supersede(&mut self, id: &str) {
        if let Some(index) = self.by_id.remove(id) {
            self.events[index] = None;
        }
    }

    fn push(&mut self, event: graph::DeltaEvent) {
        self.by_id.insert(event.id.clone(), self.events.len());
        self.events.push(Some(event));
    }

    fn remove(&mut self, id: &str) {
        self.supersede(id);
        // A tombstone can also name a series. Only its earlier instances
        // disappear, as a later page may add it back to the window.
        if !self.by_id.is_empty() {
            self.removed_before.insert(id.to_owned(), self.events.len());
        }
    }

    fn into_events(self) -> Vec<graph::DeltaEvent> {
        self.events
            .into_iter()
            .enumerate()
            .filter_map(|(index, event)| {
                let event = event?;
                let master = event.series_master_id.as_deref()?;
                let cutoff = self.removed_before.get(master).copied().unwrap_or_default();
                (index >= cutoff).then_some(event)
            })
            .collect()
    }
}

async fn persist_upserts(
    db: &Db,
    account_id: i64,
    calendar_id: i64,
    upserts: Vec<graph::DeltaEvent>,
    masters: Arc<HashMap<String, graph::DeltaEvent>>,
) -> Result<Vec<NewEventInfo>> {
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let mut fresh: Vec<NewEventInfo> = Vec::new();
        // Expand one instance at a time so a long series doesn't queue
        // hundreds of copies of the same HTML body.
        for mut ev in upserts {
            if let Some(series_id) = &ev.series_master_id {
                if let Some(series) = masters.get(series_id) {
                    inherit_fields(&mut ev, series);
                } else if let Some((row, reminder)) =
                    repo::calendar::synced_graph_occurrence(&tx, calendar_id, &ev.id, series_id)?
                {
                    // A replay without its master already has a complete copy.
                    if ev.etag.is_some() && ev.etag == row.etag {
                        continue;
                    }
                    inherit_fields(&mut ev, &stored_fields(row, reminder));
                }
            }
            let mut ics = ics_event(&ev);
            let master = ev
                .series_master_id
                .as_deref()
                .map(|id| repo::calendar::local_graph_master(&tx, calendar_id, id))
                .transpose()?
                .flatten();
            if let Some(master) = &master {
                ics.recurrence_id_ms = original_start(&ev, master);
            }
            ics.url = repo::calendar::message_link_of_remote(
                &tx,
                account_id,
                calendar_id,
                &ev.id,
                &ics.uid,
            )?;
            // Outlook names the zone that an event was made in. One made here
            // stays in the zone it was given since.
            let given = |raw: &str, uid: &str| crate::calendar::editor::read(raw, uid, None).zones;
            let zones = match &master {
                Some(master) => master
                    .ical_raw
                    .as_deref()
                    .and_then(|raw| given(raw, &master.ical_uid)),
                None => repo::calendar::graph_copy_made_here(&tx, calendar_id, &ev.id)?
                    .and_then(|(raw, uid)| given(&raw?, &uid)),
            };
            if zones.is_some() {
                ev.editor.zones = zones;
            }
            let raw = graph_event_copy(&ics, &ev.editor)?;
            let inserted = repo::calendar::upsert_remote(
                &tx,
                account_id,
                calendar_id,
                &ev.id,
                ev.etag.as_deref().unwrap_or(""),
                &raw,
                &ics,
            )?;
            if inserted && fresh.len() < MAX_NEW_EVENT_NOTIFICATIONS {
                fresh.push(NewEventInfo {
                    summary: ics.summary.clone(),
                    starts_at: ics.starts_at_ms,
                    all_day: ics.all_day,
                });
            }
            if let Some(master) = &ev.series_master_id {
                let series = ev
                    .ical_uid
                    .as_deref()
                    .map_or_else(|| master.clone(), series_uid);
                repo::calendar::set_series_master(&tx, calendar_id, &ev.id, master, &series)?;
            }
            if let Some(master) = &master {
                keep_graph_exception(&tx, master, &ev, &ics)?;
            }
        }
        tx.commit()?;
        Ok(fresh)
    })
    .await
}

/// What the pull of a calendar brought.
#[derive(Debug)]
struct Pulled {
    changed: bool,
    new_events: Vec<NewEventInfo>,
    /// How the start of a new window went, when one was due.
    renewed: Result<()>,
}

/// The changes of a calendar since the last pull, then all events of a new
/// window when too little of the old one is left ahead. The old one ends
/// first, as only its changes tell which events are new. `pushes` just went
/// up.
async fn sync_calendar(
    db: &Db,
    bus: &EventBus,
    token: &str,
    account_id: i64,
    calendar_id: i64,
    graph_cal_id: &str,
    pushes: &[PendingPush],
) -> Result<Pulled> {
    let (until, stored_token) = db
        .read(move |conn| repo::caldav::sync_state(conn, calendar_id))
        .await?;
    let until = until.and_then(|until| until.parse::<i64>().ok());
    let round = Round {
        db,
        bus,
        token,
        account_id,
        calendar_id,
        graph_cal_id,
        pushes,
    };
    let (mut changed, new_events, whole) =
        round.run(stored_token.map(|link| (link, until))).await?;
    // More than a whole window ahead is one made while the clock was wrong.
    let due = !whole
        && until.is_none_or(|until| {
            !(WINDOW_LEFT_MS..=WINDOW_FUTURE_MS + DAY_MS).contains(&(until - now_ms()))
        });
    let renewed = if due {
        round.run(None).await.map(|(any, _, _)| changed |= any)
    } else {
        Ok(())
    };
    Ok(Pulled {
        changed,
        new_events,
        renewed,
    })
}

/// One pull of a calendar, to its next delta link.
struct Round<'a> {
    db: &'a Db,
    bus: &'a EventBus,
    token: &'a str,
    account_id: i64,
    calendar_id: i64,
    graph_cal_id: &'a str,
    pushes: &'a [PendingPush],
}

impl Round<'_> {
    /// Pulls what changed since `stored`, a delta link and the end of its window
    /// if that is known, or everything in a window from now on without one.
    /// Gives whether anything changed, the events that are new, and whether it
    /// pulled everything.
    async fn run(
        &self,
        stored: Option<(String, Option<i64>)>,
    ) -> Result<(bool, Vec<NewEventInfo>, bool)> {
        let &Self {
            db,
            bus,
            token,
            account_id,
            calendar_id,
            graph_cal_id,
            pushes,
        } = self;

        // Only an incremental pull yields genuinely-new events worth announcing;
        // the initial (or re-anchored) full pull inserts the whole window.
        let mut incremental = stored.is_some();
        let now = now_ms();
        let fresh_url =
            || graph::delta_url(graph_cal_id, now - WINDOW_PAST_MS, now + WINDOW_FUTURE_MS);
        let (mut url, mut until) = match stored {
            Some(stored) => stored,
            None => (fresh_url()?, Some(now + WINDOW_FUTURE_MS)),
        };
        // The ids that the server names, those of the series of its events too.
        let mut named = HashSet::new();

        let mut restarted = false;
        let mut changed_any = false;
        let mut new_events: Vec<NewEventInfo> = Vec::new();
        let delta_link: Option<String>;
        let mut seen_links = HashSet::new();
        let mut pages = 0usize;
        let mut masters = Arc::new(HashMap::new());
        let mut deferred = PendingOccurrences::default();
        // How many events have a start that can't be read, and how the first
        // of them is written.
        let mut unread: Option<(usize, String)> = None;

        loop {
            if pages == MAX_GRAPH_DELTA_PAGES {
                return Err(CoreError::CalDav(format!(
                    "graph delta exceeded the {MAX_GRAPH_DELTA_PAGES}-page safety limit"
                )));
            }
            pages += 1;
            if !seen_links.insert(url.clone()) {
                return Err(CoreError::CalDav(
                    "graph delta repeated a pagination link".into(),
                ));
            }
            let Some(page) = graph::delta_page(Owner::Account(account_id), token, &url).await?
            else {
                // 410 Gone: the delta token expired, re-anchor the window once.
                if restarted {
                    return Err(CoreError::CalDav("graph delta restarted twice".into()));
                }
                restarted = true;
                incremental = false;
                Arc::make_mut(&mut masters).clear();
                deferred = PendingOccurrences::default();
                unread = None;
                url = fresh_url()?;
                until = Some(now + WINDOW_FUTURE_MS);
                named.clear();
                continue;
            };

            let (removed, upserts): (Vec<_>, Vec<_>) =
                page.events.into_iter().partition(|e| e.removed);

            for ev in &upserts {
                named.insert(ev.id.clone());
                named.extend(ev.series_master_id.clone());
            }
            for ev in &removed {
                named.remove(&ev.id);
            }

            if !upserts.is_empty() {
                let mut page_events = Vec::with_capacity(upserts.len());
                for ev in upserts {
                    if ev.event_type.as_deref() == Some("seriesMaster") {
                        Arc::make_mut(&mut masters).insert(ev.id.clone(), ev);
                    } else if let Some(form) = &ev.unread_start {
                        unread.get_or_insert_with(|| (0, form.clone())).0 += 1;
                    } else {
                        page_events.push(ev);
                    }
                }

                let mut ready = Vec::with_capacity(page_events.len());
                for ev in page_events {
                    deferred.supersede(&ev.id);
                    if ev
                        .series_master_id
                        .as_ref()
                        .is_some_and(|id| !masters.contains_key(id))
                    {
                        deferred.push(ev);
                    } else {
                        ready.push(ev);
                    }
                }

                if !ready.is_empty() {
                    changed_any = true;
                    push_new_events(
                        &mut new_events,
                        persist_upserts(db, account_id, calendar_id, ready, Arc::clone(&masters))
                            .await?,
                    );
                }
            }

            if !removed.is_empty() {
                changed_any = true;
                for rem in &removed {
                    Arc::make_mut(&mut masters).remove(&rem.id);
                    deferred.remove(&rem.id);
                }
                // An event outside the window is named here when it changed at
                // all, so only one inside is gone for sure.
                let deleted = db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let mut deleted = Vec::new();
                        for ev in &removed {
                            deleted.extend(match until {
                                Some(until) => repo::calendar::delete_by_href_between(
                                    &tx,
                                    calendar_id,
                                    &ev.id,
                                    until - WINDOW_FUTURE_MS - WINDOW_PAST_MS,
                                    until,
                                )?,
                                None => repo::calendar::delete_by_href(&tx, calendar_id, &ev.id)?,
                            });
                        }
                        tx.commit()?;
                        Ok(deleted)
                    })
                    .await?;
                tell_deleted(bus, deleted);
            }

            match page.next_link {
                Some(next) => url = next,
                None => {
                    delta_link = page.delta_link;
                    break;
                }
            }
        }

        // One event that can't be read holds up no other. What is here of it
        // stays, and it gets another try when the window moves on.
        if let Some((events, start)) = unread {
            tracing::warn!(
                account_id,
                calendar_id,
                events,
                start,
                "left out events of an Outlook calendar whose start can't be read"
            );
        }

        let deferred = deferred.into_events();
        if !deferred.is_empty() {
            let mut fetched = HashSet::new();
            for ev in &deferred {
                if ev.provided.subject {
                    continue;
                }
                let Some(master_id) = ev.series_master_id.as_deref() else {
                    continue;
                };
                if masters.contains_key(master_id) || !fetched.insert(master_id.to_owned()) {
                    continue;
                }
                if let Some(master) =
                    graph::get_event(Owner::Account(account_id), token, master_id).await?
                {
                    Arc::make_mut(&mut masters).insert(master_id.to_owned(), master);
                }
            }
            changed_any = true;
            push_new_events(
                &mut new_events,
                persist_upserts(db, account_id, calendar_id, deferred, masters).await?,
            );
        }

        if !incremental {
            new_events.clear();
        }

        // Everything in the window was named, so what wasn't is gone. An event
        // near its edges may be outside for the server, and one that just went
        // up may not be in its answer yet.
        let gone_from =
            (!incremental && delta_link.is_some()).then_some(now - WINDOW_PAST_MS + DAY_MS);
        let gone_until = now + WINDOW_FUTURE_MS - DAY_MS;
        let mut sent: HashSet<i64> = pushes.iter().map(|push| push.row.event.id).collect();
        if let Some(from) = gone_from {
            let unnamed;
            (unnamed, named, sent) = db
                .read(move |conn| {
                    let unnamed = repo::calendar::unnamed(
                        conn,
                        calendar_id,
                        &named,
                        &sent,
                        from,
                        gone_until,
                    )?;
                    Ok((unnamed, named, sent))
                })
                .await?;
            // A series made here is never named itself, and may only have lost
            // its occurrences in the window. It goes when Outlook has none.
            for series in unnamed.into_iter().filter(|event| event.repeats) {
                match graph::get_event(Owner::Account(account_id), token, &series.href).await {
                    Ok(None) => {}
                    Err(error @ (CoreError::Offline | CoreError::RateLimited { .. })) => {
                        return Err(error);
                    }
                    Ok(Some(_)) | Err(_) => {
                        named.insert(series.href);
                    }
                }
            }
        }
        let synced_at = now_ms();
        let (gone, deleted) = db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let gone = match gone_from {
                    Some(from) => repo::calendar::remove_unnamed(
                        &tx,
                        calendar_id,
                        &named,
                        &sent,
                        from,
                        gone_until,
                    )?,
                    None => (false, Vec::new()),
                };
                let until = until.map(|until| until.to_string());
                repo::caldav::set_sync_state(
                    &tx,
                    calendar_id,
                    until.as_deref(),
                    delta_link.as_deref(),
                    synced_at,
                )?;
                tx.commit()?;
                Ok(gone)
            })
            .await?;
        changed_any |= gone;
        tell_deleted(bus, deleted);
        Ok((changed_any, new_events, !incremental))
    }
}

fn original_start(ev: &graph::DeltaEvent, master: &SyncRow) -> Option<i64> {
    let original = ev
        .original_start_ms
        .or_else(|| (ev.event_type.as_deref() == Some("occurrence")).then_some(ev.start_ms))?;
    if !master.event.all_day {
        return Some(original);
    }
    // Graph's all-day originalStart is an instant in the creation zone;
    // our DATE recurrence IDs name UTC midnight on that calendar day. When
    // that day can't be told, the change goes to the nearest date of the
    // series rather than being left out.
    let original = graph::whole_day(
        ev.event_type.as_deref(),
        ev.all_day.then_some(ev.start_ms),
        original,
        ev.original_start_zone.as_deref(),
    )
    .unwrap_or(original);
    crate::caldav::rrule::expand(
        master.event.rrule.as_deref()?,
        master.event.starts_at,
        master
            .event
            .ends_at
            .unwrap_or(master.event.starts_at + 86_400_000)
            - master.event.starts_at,
        true,
        master.ical_raw.as_deref(),
        original - 86_400_000,
        original + 86_400_000,
    )?
    .into_iter()
    .min_by_key(|occurrence| (occurrence.original - original).abs())
    .map(|occurrence| occurrence.original)
}

/// How far, in ms, Outlook shows the occurrence `original` of the series
/// `row` from where the series' own copy has it (see [`off_clock`]).
pub(crate) fn apart(row: &SyncRow, original: i64) -> i64 {
    // With an edit still to go up, the copy's own time is the one shown.
    if row.edited.is_empty() {
        off_clock(row, original)
    } else {
        0
    }
}

/// How far, in ms, `original` is from the occurrence it names in the own copy
/// of the series `row`, made here. That is nothing unless Outlook still has
/// the series in the zone that Windows had for its place before. On any other
/// server a name can also be left from where the series was before, which says
/// nothing about where it is.
pub(crate) fn off_clock(row: &SyncRow, original: i64) -> i64 {
    const HALF_DAY_MS: i64 = DAY_MS / 2;
    let Some(rule) = row.event.rrule.as_deref() else {
        return 0;
    };
    if !row.on_outlook || row.event.all_day || row.caldav_href.is_none() || new_zone(row).is_none()
    {
        return 0;
    }
    crate::caldav::rrule::expand(
        rule,
        row.event.starts_at,
        0,
        false,
        row.ical_raw.as_deref(),
        original - HALF_DAY_MS,
        original + HALF_DAY_MS,
    )
    .into_iter()
    .flatten()
    .map(|occurrence| original - occurrence.original)
    .min_by_key(|apart| apart.abs())
    .unwrap_or_default()
}

/// The own copy of the series `row` with its occurrences changed or left out
/// on their own named by the copy's time, not by the one Outlook showed them
/// at (see [`off_clock`]). None for a series that isn't on Outlook, or in any
/// zone but the ones new in Windows.
pub(crate) fn on_own_clock(row: &SyncRow) -> Option<String> {
    new_zone(row).filter(|_| row.on_outlook)?;
    let raw = row.ical_raw.as_deref()?;
    let off = |original| off_clock(row, original);
    crate::calendar::edit::renamed_occurrences(raw, &row.ical_uid, off)
}

/// Keep only real server exceptions in the master, under its own UID. Ordinary
/// occurrences remain provider rows, not hundreds of artificial overrides.
fn keep_graph_exception(
    conn: &rusqlite::Connection,
    master: &SyncRow,
    remote: &graph::DeltaEvent,
    instance: &IcsEvent,
) -> Result<()> {
    let (Some(raw), Some(original)) = (master.ical_raw.as_deref(), instance.recurrence_id_ms)
    else {
        return Ok(());
    };
    let mut copy = crate::calendar::editor::without_graph_override(raw, &master.ical_uid, original);
    if remote.event_type.as_deref() == Some("exception") {
        let mut exception = instance.clone();
        exception.uid = master.ical_uid.clone();
        let incoming = graph_event_copy(&exception, &remote.editor)?;
        if let Some(merged) =
            crate::calendar::merge_occurrences(&copy, &incoming, &master.ical_uid, false)
        {
            copy = merged;
        }
    }
    if copy != raw {
        repo::calendar::set_occurrence_copy(conn, master.event.id, None, &copy)?;
    }
    Ok(())
}

/// Apply one queued occurrence action to the real Graph instance, including
/// changes queued before create. A missing master/instance waits, and never
/// counts as a successful no-op before a sync since then has finished. After
/// one, the deletion of an occurrence is done when the series says that
/// Outlook doesn't have it, as one may have been moved far from where it was
/// known to be.
pub(crate) async fn change_occurrence(
    db: &Db,
    token: &str,
    account_id: i64,
    master: &SyncRow,
    queued: &crate::caldav::task::QueuedOccurrence,
) -> Result<bool> {
    if !master.event.is_local {
        return Err(CoreError::Other(
            "only Outlook series created here can be edited".into(),
        ));
    }
    let Some(series) = master.caldav_href.as_deref() else {
        return Err(CoreError::Offline);
    };
    let master_id = master.event.id;
    let original = queued.occurrence;
    let instance = db
        .read(move |conn| {
            let master = repo::calendar::sync_row_for(conn, master_id)?;
            master
                .as_ref()
                .map(|master| repo::calendar::graph_occurrence_row(conn, master, original))
                .transpose()
                .map(Option::flatten)
        })
        .await?;
    let owner = Owner::Account(account_id);
    let target = match instance.as_ref().and_then(|row| row.caldav_href.clone()) {
        Some(id) => id,
        None => {
            let moved_to = master
                .ical_raw
                .as_deref()
                .and_then(|raw| crate::calendar::occurrence_start(raw, original))
                .unwrap_or(original);
            let id = graph::occurrence_id(
                owner,
                token,
                series,
                original,
                moved_to,
                master.event.all_day,
            )
            .await?;
            match id {
                Some(id) => id,
                None => {
                    let calendar_id = master.event.calendar_id;
                    let at = [master.ical_raw.as_deref(), master.server_raw.as_deref()]
                        .into_iter()
                        .flatten()
                        .flat_map(crate::calendar::parse_ics)
                        .filter(|event| {
                            event.uid == master.ical_uid && event.recurrence_id_ms.is_none()
                        })
                        .filter_map(|event| event.dtstamp_ms)
                        .map(|stamp| stamp.saturating_add(1_000))
                        .fold(queued.at, i64::max);
                    // A partial/failed delta never advances last_synced_at.
                    // A pull before create succeeded doesn't count either:
                    // its acknowledgement persists a fresh master DTSTAMP.
                    // That stamp has second precision, so wait beyond its
                    // whole second before spending bounded retries.
                    let pulled = db
                        .read(move |conn| {
                            let Some(id) = calendar_id else {
                                return Ok(None);
                            };
                            Ok(repo::caldav::get_calendar(conn, id)?
                                .filter(|calendar| calendar.last_synced_at > Some(at)))
                        })
                        .await?;
                    let Some(calendar) = pulled else {
                        return Err(CoreError::Offline);
                    };
                    if queued.change.is_some() {
                        return Err(CoreError::Other("Outlook no longer contains this occurrence; reopen the series to review the change".into()));
                    }
                    let moved = graph::changed_occurrence_id(
                        owner,
                        token,
                        &calendar.url,
                        series,
                        original,
                        master.event.all_day,
                    )
                    .await?;
                    match moved {
                        Some(id) => id,
                        // Deleted there as well, it has nothing left to do.
                        None => return Ok(false),
                    }
                }
            }
        }
    };
    let Some(change) = &queued.change else {
        graph::delete_calendar_event(owner, token, &target).await?;
        if let Some(calendar) = master.event.calendar_id {
            db.write(move |conn| repo::calendar::delete_by_href(conn, calendar, &target))
                .await?;
        }
        return Ok(true);
    };
    let raw = master
        .ical_raw
        .as_deref()
        .ok_or_else(|| CoreError::Other("the repeating event's calendar copy is missing".into()))?;
    // When only a meeting link/body field changed, retain the actual
    // instance's other body fields and HTML, not a stale master description.
    let mut baseline = raw.to_owned();
    if let Some(instance) = &instance
        && let Some(raw) = instance.ical_raw.as_deref()
        && let Some(mut event) = crate::calendar::parse_ics(raw).into_iter().next()
    {
        let details = crate::calendar::editor::read(raw, &instance.ical_uid, Some(original));
        event.uid = master.ical_uid.clone();
        event.recurrence_id_ms = Some(original);
        let incoming = graph_event_copy(&event, &details)?;
        baseline =
            crate::calendar::editor::without_graph_override(&baseline, &master.ical_uid, original);
        baseline =
            crate::calendar::merge_occurrences(&baseline, &incoming, &master.ical_uid, false)
                .unwrap_or(baseline);
    }
    let raw = queued
        .applied(&baseline, &master.ical_uid, false)
        .ok_or_else(|| CoreError::Other("this occurrence cannot be written to Outlook".into()))?;
    let occurrence = crate::calendar::edit::occurrence_read(&raw, &master.ical_uid, original)
        .ok_or_else(|| CoreError::Other("this occurrence is no longer in the series".into()))?;
    let mut row = master.clone();
    row.ical_raw = Some(raw);
    row.event.summary = occurrence.summary.clone();
    row.event.description = occurrence.description.clone();
    row.event.location = occurrence.location.clone();
    row.event.join_url = occurrence.join_url.clone();
    row.event.starts_at = occurrence.starts_at_ms;
    row.event.ends_at = occurrence.ends_at_ms;
    let mut fields = EditedFields::default();
    for (changed, field) in [
        (change.summary.is_some(), EditedFields::SUMMARY),
        (change.location.is_some(), EditedFields::LOCATION),
        (change.description.is_some(), EditedFields::DESCRIPTION),
        (change.join_url.is_some(), EditedFields::JOIN_URL),
        (
            change.starts_at.is_some() || change.length.is_some(),
            EditedFields::TIMES,
        ),
    ] {
        if changed {
            fields = fields | field;
        }
    }
    if let Some(editor) = &change.editor {
        if editor.html.is_some() {
            fields = fields | EditedFields::DESCRIPTION;
        }
        if editor.categories.is_some() {
            fields = fields | EditedFields::CATEGORIES;
        }
        if editor.rrule.is_some() {
            return Err(CoreError::Other(
                "change Outlook's repeating pattern for the whole series".into(),
            ));
        }
    }
    if !fields.is_empty() {
        let mut event = graph_event(&row.event, fields);
        editor_fields_at(&mut event, &row, fields, Some(original))?;
        graph::update_calendar_event(owner, token, &target, &event).await?;
        // The action will leave the queue now. Keep its confirmed values in
        // the materialized instance until the next delta arrives, otherwise
        // dropping the pending overlay would briefly undo the user's edit.
        if let Some(calendar) = master.event.calendar_id {
            let details = crate::calendar::editor::read(
                row.ical_raw.as_deref().unwrap_or_default(),
                &master.ical_uid,
                Some(original),
            );
            let mut stored = occurrence;
            stored.uid = instance
                .as_ref()
                .map_or_else(|| target.clone(), |row| row.ical_uid.clone());
            stored.recurrence_id_ms = Some(original);
            let raw = graph_event_copy(&stored, &details)?;
            let series = series.to_owned();
            let uid = master.ical_uid.clone();
            let reminder_source = instance.as_ref().map_or(master_id, |row| row.event.id);
            db.write(move |conn| {
                // This PATCH did not touch reminders. The synthesized ICS
                // doesn't carry Graph's separate reminder field.
                stored.reminder_minutes = conn.query_row(
                    "SELECT reminder_minutes FROM calendar_events WHERE id = ?1",
                    [reminder_source],
                    |row| row.get(0),
                )?;
                repo::calendar::upsert_remote(
                    conn, account_id, calendar, &target, "", &raw, &stored,
                )?;
                repo::calendar::set_series_master(conn, calendar, &target, &series, &uid)
            })
            .await?;
        }
    }
    Ok(true)
}

/// The class id every Exchange meeting's GlobalObjectId starts with
/// (MS-OXOCAL 2.2.1.27).
const GLOBAL_OBJECT_ID_CLASS: [u8; 16] = [
    0x04, 0x00, 0x00, 0x00, 0x82, 0x00, 0xE0, 0x00, 0x74, 0xC5, 0xB7, 0x10, 0x1A, 0x82, 0xE0, 0x08,
];

/// The iCalendar UID a meeting got from outside Exchange, when `ical_uid`
/// is the hex form of the GlobalObjectId Exchange keeps it in. After the
/// class id, a date, a creation time and eight reserved bytes come the
/// data's length and the data, which for such a UID is "vCal-Uid", then
/// 01 00 00 00, then the UID (MS-OXCICAL 2.1.3.1.1.20.26). A meeting made in
/// Exchange has no such data: its hex id is its UID.
fn third_party_uid(ical_uid: &str) -> Option<String> {
    if ical_uid.len() < 80 || !ical_uid.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..ical_uid.len())
        .step_by(2)
        .map(|at| {
            ical_uid
                .get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        })
        .collect::<Option<Vec<u8>>>()?;
    if bytes.get(..16)? != GLOBAL_OBJECT_ID_CLASS {
        return None;
    }
    let size = u32::from_le_bytes(bytes.get(36..40)?.try_into().ok()?) as usize;
    let data = bytes.get(40..40usize.checked_add(size)?)?;
    let uid = data.strip_prefix(b"vCal-Uid\x01\x00\x00\x00")?;
    let uid = std::str::from_utf8(uid).ok()?.trim_end_matches('\0');
    (!uid.is_empty()).then(|| uid.to_string())
}

/// The UID of the series an occurrence's iCalUId belongs to: the UID its
/// invitation carried, or, for a meeting made in Exchange, Exchange's id for
/// the series, which is the occurrence's with its date left out
/// (PidLidCleanGlobalObjectId, MS-OXOCAL 2.2.1.28).
pub(crate) fn series_uid(ical_uid: &str) -> String {
    if let Some(uid) = third_party_uid(ical_uid) {
        return uid;
    }
    let is_object_id = ical_uid.len() >= 80
        && ical_uid.is_ascii()
        && ical_uid[..32].eq_ignore_ascii_case(&hex(&GLOBAL_OBJECT_ID_CLASS));
    if !is_object_id {
        return ical_uid.to_string();
    }
    // Bytes 16 to 19 hold the occurrence's date.
    format!("{}00000000{}", &ical_uid[..32], &ical_uid[40..]).to_ascii_uppercase()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// Map a Graph delta event onto the shared calendar row shape. Occurrences
/// and exceptions of a series all share one iCalUId, so their local uid is
/// the (unique) Graph id instead - only single instances keep the iCalUId,
/// which lets the row adopt an earlier mail-invite copy of the same event.
/// A meeting from outside Exchange is known by the UID its invitation
/// carried, which Exchange keeps inside its own id.
fn ics_event(ev: &graph::DeltaEvent) -> IcsEvent {
    let uid = match ev.event_type.as_deref() {
        Some("singleInstance") | None => ev
            .ical_uid
            .clone()
            .map(|uid| third_party_uid(&uid).unwrap_or(uid))
            .unwrap_or_else(|| ev.id.clone()),
        _ => ev.id.clone(),
    };
    // The whole body, which the preview cuts short at 255 characters.
    let body = ev.body.as_deref().or(ev.body_preview.as_deref());
    // Graph gives a Teams meeting's link; another service's is in the text.
    let join_url = ev.join_url.clone().or_else(|| meeting_link_in_text(ev));
    IcsEvent {
        uid,
        method: None,
        summary: ev.subject.clone(),
        location: ev.location.clone(),
        organizer: ev.organizer_email.clone(),
        organizer_name: None,
        dtstamp_ms: None,
        // HTML and plain description are one consistent pair. Only our
        // plain-text round trip strips the separately appended meeting URL;
        // stripping it from HTML's text would make valid formatting look stale.
        description: body.and_then(|body| {
            description_from_body(
                body,
                if ev.editor.html.is_some() {
                    None
                } else {
                    join_url.as_deref()
                },
            )
        }),
        attendees: ev
            .attendees
            .iter()
            .map(|a| {
                let (role, cutype) = match a.kind.as_deref() {
                    Some("optional") => (Some("OPT-PARTICIPANT"), None),
                    Some("resource") => (None, Some("RESOURCE")),
                    _ => (None, None),
                };
                IcsAttendee {
                    email: a.email.clone(),
                    name: a.name.clone(),
                    partstat: a.partstat.clone(),
                    role: role.map(str::to_owned),
                    cutype: cutype.map(str::to_owned),
                    ..Default::default()
                }
            })
            .collect(),
        join_url,
        url: None,
        sequence: 0,
        rrule: None,
        tzid: None,
        recurrence_id_ms: ev.original_start_ms,
        recurrence_id: None,
        starts_at_ms: ev.start_ms,
        ends_at_ms: ev.end_ms,
        all_day: ev.all_day,
        status: Some(
            if ev.cancelled {
                "CANCELLED"
            } else {
                "CONFIRMED"
            }
            .to_string(),
        ),
        // Graph isn't asked for it (`showAs`).
        transparent: false,
        reminder_minutes: ev.reminder_minutes,
    }
}

/// How far apart two times of a reminder may be and still be the same one:
/// Graph keeps whole seconds, and the clocks of devices differ a little.
const SLACK_MS: i64 = 60_000;

/// Tell Outlook that the reminder of an occurrence was dismissed, or
/// snoozed, here (`ack`), for the user's other devices and apps. Only in
/// the user's own calendars: Exchange keeps a reminder for the mailbox
/// whose calendar has the event, and a calendar shared with the user is
/// another's. Outlook keeps one reminder for a whole series, on its master,
/// which a dismissal moves on to the next occurrence (MS-OXORMDR
/// 3.1.4.6.2), so an occurrence's dismissal or snooze goes only while
/// Outlook reminds of that one. Nor where Outlook dismissed the reminder
/// already. The event's copy here doesn't change.
pub async fn tell_reminder(
    db: &Db,
    token: &str,
    account_id: i64,
    row: &SyncRow,
    calendar: &Calendar,
    ack: &QueuedAcknowledgement,
    owned: &mut HashMap<i64, bool>,
) -> Result<()> {
    let now = now_ms();
    let Some(href) = row.caldav_href.as_deref() else {
        return Ok(());
    };
    if ack.until.is_some_and(|until| until <= now) {
        return Ok(());
    }
    let owner = Owner::Account(account_id);
    if !owns(owner, token, calendar.id, &calendar.url, owned).await? {
        return Ok(());
    }
    let (event_id, occurrence) = (ack.event_id, ack.occurrence);
    let (series, state, next) = db
        .read(move |conn| {
            Ok((
                repo::calendar::series_master_of(conn, event_id)?,
                repo::event_reminders::get(conn, event_id, occurrence)?,
                repo::event_reminders::next_in_series(conn, event_id)?,
            ))
        })
        .await?;
    let over = state.is_none_or(|state| state.ends_at <= now);
    let told = match (series, ack.until) {
        (None, None) => graph::dismiss_reminder(owner, token, href).await,
        (None, Some(_)) if over => Ok(false),
        (None, Some(until)) => match graph::reminder_signal(owner, token, href).await {
            Ok(ReminderSignal::At(_)) => graph::snooze_reminder(owner, token, href, until).await,
            other => other.map(|_| false),
        },
        // Which occurrence Outlook reminds of goes by the time it keeps,
        // which is of another zone for an all-day event (MS-OXOCAL
        // 3.1.5.5), and nothing is left to remind of once it ended.
        (Some(_), _) if row.event.all_day || over => Ok(false),
        (Some(series), until) => match graph::reminder_signal(owner, token, &series).await {
            Ok(signal) if reminds_now(signal, next, now) => match until {
                None => graph::dismiss_reminder(owner, token, &series).await,
                // No later than the next occurrence's reminder (MS-OXORMDR
                // 3.1.4.7.2).
                Some(until) => {
                    let until = next.map_or(until, |next| until.min(next));
                    graph::snooze_reminder(owner, token, &series, until).await
                }
            },
            other => other.map(|_| false),
        },
    };
    match told {
        // Turned down: the dismissal stays on this device.
        Ok(_) | Err(CoreError::NeedsReauth) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Follow what Outlook keeps of the reminders here that it may have
/// dismissed or snoozed elsewhere (see
/// [`repo::event_reminders::outlook_reminders`]), in the user's own
/// calendars (see [`tell_reminder`]). Graph's changes to an event don't
/// carry when its reminder goes off next, so Outlook is asked for that of
/// each. `tokens` signs in to each Outlook connection of account
/// `account_id`, by its id. Whether a reminder here changed.
pub async fn follow_reminders(
    db: &Db,
    tokens: &[(i64, &str)],
    account_id: i64,
    owned: &mut HashMap<i64, bool>,
) -> Result<bool> {
    let now = now_ms();
    let reminders = db
        .read(move |conn| repo::event_reminders::outlook_reminders(conn, account_id, now))
        .await?;
    let owner = Owner::Account(account_id);
    let mut signals: HashMap<String, ReminderSignal> = HashMap::new();
    let mut follow = Vec::new();
    for reminder in reminders {
        let Some(&(_, token)) = tokens.iter().find(|(id, _)| *id == reminder.connection_id) else {
            continue;
        };
        if !owns(
            owner,
            token,
            reminder.calendar_id,
            &reminder.calendar,
            owned,
        )
        .await?
        {
            continue;
        }
        // A series' reminder is its master's.
        let target = reminder.series.as_deref().unwrap_or(&reminder.event);
        let signal = match signals.get(target) {
            Some(&signal) => signal,
            None => {
                let signal = match graph::reminder_signal(owner, token, target).await {
                    Ok(signal) => signal,
                    Err(error @ (CoreError::Offline | CoreError::RateLimited { .. })) => {
                        return Err(error);
                    }
                    Err(error) => {
                        tracing::info!(%error, "the reminder of an Outlook event is unknown");
                        ReminderSignal::Unknown
                    }
                };
                signals.insert(target.to_owned(), signal);
                signal
            }
        };
        if let Some(followed) = followed(signal, &reminder, now) {
            follow.push((reminder.state, followed));
        }
    }
    if follow.is_empty() {
        return Ok(false);
    }
    db.write(move |conn| {
        let mut changed = false;
        for (seen, followed) in &follow {
            let until = match followed {
                Followed::Dismissed => None,
                Followed::Snoozed(until) => Some(*until),
            };
            changed |= repo::event_reminders::follow(conn, seen, now, until)?;
        }
        Ok(changed)
    })
    .await
}

/// Whether calendar `calendar_id` (`url` in Graph) is the user's own (see
/// [`graph::owns_calendar`]), asked once a cycle. One Graph won't say of
/// isn't.
async fn owns(
    owner: Owner,
    token: &str,
    calendar_id: i64,
    url: &str,
    owned: &mut HashMap<i64, bool>,
) -> Result<bool> {
    if let Some(&known) = owned.get(&calendar_id) {
        return Ok(known);
    }
    let mine = match graph::owns_calendar(owner, token, url).await {
        Ok(mine) => mine,
        Err(error @ (CoreError::Offline | CoreError::RateLimited { .. })) => return Err(error),
        Err(error) => {
            tracing::info!(%error, "whose an Outlook calendar is remains unknown");
            false
        }
    };
    owned.insert(calendar_id, mine);
    Ok(mine)
}

/// Whether Outlook reminds of an occurrence now by the time `signal` it
/// keeps for the occurrence's series, while the next occurrence's reminder
/// goes off at `next`: Outlook's reminder is of the latest occurrence whose
/// own reminder goes off by that time (MS-OXORMDR 3.1.4.5.3), so this one
/// while it is due and the next one's isn't.
fn reminds_now(signal: ReminderSignal, next: Option<i64>, now: i64) -> bool {
    matches!(signal, ReminderSignal::At(at) if at <= now + SLACK_MS)
        && next.is_none_or(|next| next > now + SLACK_MS)
}

/// What became of a reminder here elsewhere, by Outlook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Followed {
    Dismissed,
    Snoozed(i64),
}

/// What became of `reminder` elsewhere by what Outlook keeps of it,
/// `signal`, if anything: turned off, as a dismissal leaves an event that
/// doesn't repeat (MS-OXORMDR 3.1.4.6.1); gone on to the series' next
/// occurrence, as a dismissal leaves a series; or put off to a later time
/// than it went off at, which a snooze does, unless that is the snooze it
/// has here. A reminder put off past its occurrence's end is over.
fn followed(signal: ReminderSignal, reminder: &OutlookReminder, now: i64) -> Option<Followed> {
    let at = match signal {
        ReminderSignal::Unknown => return None,
        ReminderSignal::Off => return Some(Followed::Dismissed),
        ReminderSignal::At(at) => at,
    };
    let state = &reminder.state;
    if at >= state.ends_at
        || reminder
            .next_in_series
            .is_some_and(|next| at >= next - SLACK_MS)
    {
        return Some(Followed::Dismissed);
    }
    let snoozed_here = state.dismissed_at.and(state.next_at);
    let snoozed = at > now
        && at > state.due_at + SLACK_MS
        && snoozed_here.is_none_or(|until| (at - until).abs() >= SLACK_MS);
    snoozed.then_some(Followed::Snoozed(at))
}

#[cfg(test)]
#[path = "graphcal/tests.rs"]
mod sync_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

    /// A reminder on screen here of an Outlook event that went off at
    /// `due_at` and ends at `ends_at`.
    fn outlook_reminder(due_at: i64, ends_at: i64) -> OutlookReminder {
        OutlookReminder {
            state: repo::event_reminders::ReminderState {
                event_id: 7,
                occurrence: 0,
                account_id: 1,
                due_at,
                ends_at,
                shown_at: Some(due_at),
                next_at: None,
                dismissed_at: None,
                withdrawn_at: None,
            },
            connection_id: 2,
            calendar_id: 3,
            calendar: "AAMkCal".into(),
            event: "AAMkEvent".into(),
            series: None,
            next_in_series: None,
        }
    }

    #[test]
    fn a_reminder_follows_what_outlook_says_became_of_it() {
        let now = 1_800_000_000_000;
        let due = now - 2 * MINUTE;
        let reminder = outlook_reminder(due, now + 45 * MINUTE);
        let at = ReminderSignal::At;
        // As it went off, or snoozed elsewhere and back again.
        for signal in [at(due), at(now - MINUTE), at(now), ReminderSignal::Unknown] {
            assert_eq!(followed(signal, &reminder, now), None, "{signal:?}");
        }
        assert_eq!(
            followed(at(now + 10 * MINUTE), &reminder, now),
            Some(Followed::Snoozed(now + 10 * MINUTE))
        );
        for over in [ReminderSignal::Off, at(now + 45 * MINUTE)] {
            assert_eq!(
                followed(over, &reminder, now),
                Some(Followed::Dismissed),
                "{over:?}"
            );
        }
        // Not yet due by a clock a little ahead of Outlook's.
        let early = outlook_reminder(now + 20_000, now + 45 * MINUTE);
        assert_eq!(followed(at(now + 20_000), &early, now), None);

        // Snoozed here already, which Outlook has, to the second.
        let mut snoozed = reminder.clone();
        snoozed.state.dismissed_at = Some(now - MINUTE);
        snoozed.state.next_at = Some(now + 4 * MINUTE + 500);
        assert_eq!(followed(at(now + 4 * MINUTE), &snoozed, now), None);
        assert_eq!(
            followed(at(now + 9 * MINUTE), &snoozed, now),
            Some(Followed::Snoozed(now + 9 * MINUTE))
        );
        assert_eq!(
            followed(ReminderSignal::Off, &snoozed, now),
            Some(Followed::Dismissed)
        );
        // Outlook's own snooze ran out, and the one here waits.
        assert_eq!(followed(at(now - MINUTE), &snoozed, now), None);
    }

    #[test]
    fn an_occurrences_reminder_follows_the_one_outlook_keeps_for_its_series() {
        let now = 1_800_000_000_000;
        let due = now - 2 * MINUTE;
        let mut reminder = outlook_reminder(due, now + 45 * MINUTE);
        reminder.series = Some("AAMkSeries".into());
        let next = due + 24 * 60 * MINUTE;
        reminder.next_in_series = Some(next);
        let at = ReminderSignal::At;
        assert_eq!(followed(at(due), &reminder, now), None);
        assert_eq!(
            followed(at(now + 5 * MINUTE), &reminder, now),
            Some(Followed::Snoozed(now + 5 * MINUTE))
        );
        // Dismissed: on to the next occurrence's, or none left.
        let none_left = chrono::NaiveDate::from_ymd_opt(4501, 1, 1)
            .and_then(|day| day.and_hms_opt(0, 0, 0))
            .unwrap()
            .and_utc()
            .timestamp_millis();
        for dismissed in [next, none_left] {
            assert_eq!(
                followed(at(dismissed), &reminder, now),
                Some(Followed::Dismissed)
            );
        }
        // Daily, with a reminder a day ahead: the next occurrence's comes
        // before this one ends.
        reminder.state.ends_at = now + 3 * 24 * 60 * MINUTE;
        reminder.next_in_series = Some(now + 60 * MINUTE);
        assert_eq!(
            followed(at(now + 60 * MINUTE), &reminder, now),
            Some(Followed::Dismissed)
        );
        assert_eq!(
            followed(at(now + 10 * MINUTE), &reminder, now),
            Some(Followed::Snoozed(now + 10 * MINUTE))
        );
    }

    #[test]
    fn outlook_is_told_of_a_series_occurrence_only_while_it_reminds_of_that_one() {
        let now = 1_800_000_000_000;
        let at = ReminderSignal::At;
        assert!(reminds_now(at(now - 5 * MINUTE), None, now));
        assert!(reminds_now(at(now + 30_000), Some(now + 60 * MINUTE), now));
        // Dismissed or snoozed elsewhere, on to a later occurrence, or off.
        assert!(!reminds_now(at(now + 10 * MINUTE), None, now));
        assert!(!reminds_now(ReminderSignal::Off, None, now));
        assert!(!reminds_now(ReminderSignal::Unknown, None, now));
        // The next occurrence's reminder is out too, so Outlook's is of that.
        assert!(!reminds_now(at(now - 5 * MINUTE), Some(now - MINUTE), now));
    }

    /// A GlobalObjectId as Exchange builds it, in hex, around `data`.
    fn global_object_id(data: &[u8]) -> String {
        occurrence_object_id([0; 4], data)
    }

    /// The same for one occurrence: `date` is its year (two bytes), month
    /// and day.
    fn occurrence_object_id(date: [u8; 4], data: &[u8]) -> String {
        let mut bytes = GLOBAL_OBJECT_ID_CLASS.to_vec();
        bytes.extend(date);
        bytes.extend([0x10, 0x8D, 0x2B, 0x33, 0x45, 0x67, 0xDC, 0x01]); // creation time
        bytes.extend([0; 8]);
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes.iter().map(|byte| format!("{byte:02X}")).collect()
    }

    #[test]
    fn the_meeting_link_goes_up_in_the_body_and_comes_back_apart() {
        let link = "https://meet.google.com/abc-defg-hij";
        let body = event_body(Some("Agenda\n- budget\n"), Some(link));
        assert_eq!(body, format!("Agenda\n- budget\n\n{link}"));
        assert_eq!(event_body(None, Some(link)), link);
        assert_eq!(event_body(Some("Agenda"), None), "Agenda");
        assert_eq!(event_body(None, None), "");
        // A description that has the link already keeps it where it is.
        let written = format!("Call at {link} sharp");
        assert_eq!(event_body(Some(&written), Some(link)), written);

        // Outlook gives the body back with its own line ends.
        let back = format!("Agenda\n- budget\n\n{link}\n");
        assert_eq!(
            description_from_body(&back, Some(link)).as_deref(),
            Some("Agenda\n- budget")
        );
        assert_eq!(description_from_body(link, Some(link)), None);
        assert_eq!(
            description_from_body(&written, Some(link)).as_deref(),
            Some(written.as_str()),
            "a link inside the text stays"
        );
        assert_eq!(
            description_from_body(&format!("Join:{link}"), Some(link)).as_deref(),
            Some(format!("Join:{link}").as_str())
        );
        assert_eq!(
            description_from_body("Agenda\n", None).as_deref(),
            Some("Agenda")
        );
    }

    fn delta_event() -> graph::DeltaEvent {
        graph::DeltaEvent {
            id: "AAMkAD1".into(),
            removed: false,
            ical_uid: Some("plan@example.com".into()),
            event_type: Some("singleInstance".into()),
            series_master_id: None,
            original_start_ms: None,
            original_start_zone: None,
            etag: None,
            subject: Some("Planning".into()),
            body: None,
            body_preview: None,
            location: None,
            organizer_email: None,
            attendees: Vec::new(),
            join_url: None,
            start_ms: 1_000,
            end_ms: Some(2_000),
            unread_start: None,
            all_day: false,
            cancelled: false,
            reminder_minutes: None,
            provided: Default::default(),
            editor: Default::default(),
        }
    }

    #[test]
    fn outlook_editor_metadata_joins_the_lossless_calendar_copy() {
        let mut delta = delta_event();
        delta.editor.categories = vec!["Work".into(), "Planning".into()];
        delta.editor.html =
            Some("<p><b>Agenda</b> <span style=\"color:#b91c1c\">red</span></p>".into());
        delta.body = delta.editor.html.as_deref().map(crate::mime::html_to_text);
        let event = ics_event(&delta);
        let raw = crate::calendar::editor::event_copy(&event, &delta.editor).unwrap();
        let details = crate::calendar::editor::read(&raw, &event.uid, None);
        assert_eq!(details.categories, vec!["Work", "Planning"]);
        assert!(details.html.unwrap().contains("color:#b91c1c"));
        assert_eq!(
            crate::calendar::parse_ics(&raw).remove(0).starts_at_ms,
            event.starts_at_ms
        );
    }

    #[test]
    fn an_event_comes_down_with_its_whole_description() {
        let link = "https://acme.zoom.us/j/123";
        let mut delta = graph::DeltaEvent {
            body: Some(format!("{}\n\n{link}", "Notes. ".repeat(60).trim_end())),
            body_preview: Some("Notes. Notes.".into()),
            ..delta_event()
        };
        let ev = ics_event(&delta);
        assert_eq!(ev.join_url.as_deref(), Some(link));
        assert_eq!(
            ev.description.as_deref(),
            Some("Notes. ".repeat(60).trim_end())
        );

        // Without the body, the preview it had before.
        delta.body = None;
        let ev = ics_event(&delta);
        assert_eq!(ev.description.as_deref(), Some("Notes. Notes."));
        assert_eq!(ev.join_url, None);
    }

    #[test]
    fn formatted_bodies_keep_their_matching_plain_text_even_with_a_trailing_join_url() {
        let link = "https://meet.google.com/abc-defg-hij";
        let html = format!("<p>Agenda</p><p>{link}</p>");
        let body = crate::mime::html_to_text(&html);
        let mut delta = delta_event();
        delta.body = Some(body.clone());
        delta.editor.html = Some(html);
        let event = ics_event(&delta);
        assert_eq!(event.join_url.as_deref(), Some(link));
        assert_eq!(event.description.as_deref(), Some(body.trim()));
        let raw = graph_event_copy(&event, &delta.editor).unwrap();
        assert!(
            crate::calendar::editor::read(&raw, &event.uid, None)
                .html
                .is_some(),
            "valid formatted Graph bodies must pass stale-HTML detection",
        );
        delta.editor.html = None;
        assert_eq!(ics_event(&delta).description.as_deref(), Some("Agenda"));
    }

    #[test]
    fn guests_keep_how_outlook_invites_them() {
        let guest = |email: &str, kind: Option<&str>| graph::DeltaAttendee {
            email: email.into(),
            name: None,
            partstat: Some("NEEDS-ACTION".into()),
            kind: kind.map(Into::into),
        };
        let delta = graph::DeltaEvent {
            attendees: vec![
                guest("ana@example.com", Some("required")),
                guest("bo@example.com", Some("optional")),
                guest("room-1@example.com", Some("resource")),
                guest("cy@example.com", None),
            ],
            ..delta_event()
        };
        let stored: Vec<crate::models::EventAttendee> = ics_event(&delta)
            .attendees
            .iter()
            .map(crate::models::EventAttendee::from)
            .collect();
        let kept = |guests: &[crate::models::EventAttendee]| {
            guests
                .iter()
                .map(|g| (g.role.clone(), g.cutype.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kept(&stored),
            [
                (None, None),
                (Some("OPT-PARTICIPANT".into()), None),
                (None, Some("RESOURCE".into())),
                (None, None),
            ]
        );
        assert_eq!(
            stored.iter().map(graph_attendee_kind).collect::<Vec<_>>(),
            ["required", "optional", "resource", "required"]
        );

        // A guest from an invitation, as iCalendar names them. Its defaults
        // are left out.
        let invited = |role: &str, cutype: &str| IcsAttendee {
            email: "dee@example.com".into(),
            role: Some(role.into()),
            cutype: Some(cutype.into()),
            ..IcsAttendee::default()
        };
        let guests: Vec<crate::models::EventAttendee> = [
            invited("REQ-PARTICIPANT", "INDIVIDUAL"),
            invited("CHAIR", "INDIVIDUAL"),
            invited("REQ-PARTICIPANT", "ROOM"),
        ]
        .iter()
        .map(crate::models::EventAttendee::from)
        .collect();
        assert_eq!(
            kept(&guests),
            [
                (None, None),
                (Some("CHAIR".into()), None),
                (None, Some("ROOM".into())),
            ]
        );
        assert_eq!(
            guests.iter().map(graph_attendee_kind).collect::<Vec<_>>(),
            ["required", "required", "resource"]
        );
    }

    #[test]
    fn an_update_sends_only_what_was_edited() {
        let event = crate::models::CalendarEvent {
            id: 1,
            account_id: 1,
            message_id: None,
            summary: Some("Planning".into()),
            location: None,
            organizer: Some("me@example.com".into()),
            description: Some("Agenda".into()),
            attendees: vec![crate::models::EventAttendee {
                email: "ana@example.com".into(),
                name: None,
                partstat: None,
                answered_at: None,
                role: None,
                cutype: None,
            }],
            join_url: Some("https://meet.google.com/abc-defg-hij".into()),
            url: None,
            rsvp_status: None,
            is_local: true,
            editable: true,
            deletable: true,
            calendar_id: Some(1),
            rrule: None,
            starts_at: 1_000,
            ends_at: Some(2_000),
            all_day: false,
            status: None,
            method: None,
            invited: false,
            answerable: false,
            removable: false,
            private: false,
            owner: None,
            recurrence_id: None,
        };
        let ev = graph_event(&event, EditedFields::LOCATION);
        assert_eq!(
            ev.location,
            Some(None),
            "an emptied location empties Outlook's"
        );
        assert!(ev.subject.is_none() && ev.body.is_none() && ev.times.is_none());
        assert!(ev.attendees.is_none() && ev.reminder.is_none());

        let ev = graph_event(&event, EditedFields::JOIN_URL);
        assert_eq!(
            ev.body.as_deref(),
            Some("Agenda\n\nhttps://meet.google.com/abc-defg-hij")
        );
        assert!(ev.location.is_none());

        let ev = graph_event(&event, EditedFields::ALL);
        assert_eq!(ev.subject, Some("Planning"));
        assert_eq!(
            ev.times.map(|t| (t.start_ms, t.end_ms)),
            Some((1_000, 2_000))
        );
        assert_eq!(ev.attendees.map(|a| a.len()), Some(1));
    }

    #[test]
    fn a_meeting_from_outside_exchange_keeps_its_own_uid() {
        let mut data = b"vCal-Uid\x01\x00\x00\x00".to_vec();
        data.extend(b"review-1@example.com\0");
        let hex = global_object_id(&data);
        assert_eq!(
            third_party_uid(&hex).as_deref(),
            Some("review-1@example.com")
        );
        assert_eq!(
            third_party_uid(&hex.to_ascii_lowercase()).as_deref(),
            Some("review-1@example.com")
        );

        // A meeting made in Exchange, and anything else, keeps its iCalUId.
        let native = global_object_id(&[0x3A, 0x9F, 0x01, 0xC4, 0x77, 0x0E, 0x5B, 0x12]);
        assert_eq!(third_party_uid(&native), None);
        assert_eq!(third_party_uid("review-1@example.com"), None);
        assert_eq!(third_party_uid(&hex[..hex.len() - 4]), None, "cut short");
    }

    #[test]
    fn an_occurrence_belongs_to_the_series_its_invitation_named() {
        let november_16 = [0x07, 0xEA, 0x0B, 0x10];
        let mut data = b"vCal-Uid\x01\x00\x00\x00".to_vec();
        data.extend(b"weekly@example.com\0");
        assert_eq!(
            series_uid(&occurrence_object_id(november_16, &data)),
            "weekly@example.com"
        );

        // A series made in Exchange is its occurrences' id without the date.
        let native = [0x3A, 0x9F, 0x01, 0xC4, 0x77, 0x0E, 0x5B, 0x12];
        assert_eq!(
            series_uid(&occurrence_object_id(november_16, &native).to_ascii_lowercase()),
            global_object_id(&native)
        );
        assert_eq!(series_uid("weekly@example.com"), "weekly@example.com");
    }
}
