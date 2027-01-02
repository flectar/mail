//! Push local changes to the server: PUT with If-Match (edit) or
//! If-None-Match:* (create), DELETE with If-Match. Conflict policy on 412:
//! the server wins - its copy replaces the local row and the user's edit is
//! preserved as a detached local-only duplicate (nobody is emailed).

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use crate::calendar::edit::{
    Acknowledgement, EditAttendee, EventEdit, MEETING_LINKS, acknowledged, edited, with_reminders,
};
use crate::calendar::{escape, fmt_utc, fold, own_meeting_link, parse_ics, push_prop};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::calendar::SyncRow;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::{Calendar, CalendarEvent, now_ms};

use super::discovery::{Access, Scheduling};
use super::route::PendingPush;
use super::sync::Synced;
use super::task::QueuedOccurrence;
use super::{DavResponse, Transport};

/// Push the changes routed to one connection. Keep the first failure for
/// Settings and leave failed rows pending. Only a lost connection, a server
/// that asks to wait or the need to sign in again stops the rest of the cycle.
pub async fn push_routed(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    account_id: i64,
    self_email: &str,
    pushes: &[PendingPush],
) -> Result<Synced> {
    let mut synced = Synced::default();
    for push in pushes {
        match push_row(db, bus, t, account_id, self_email, push).await {
            Ok(()) => synced.changed = true,
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::Offline
                | CoreError::RateLimited { .. }),
            ) => return Err(error),
            Err(error) => {
                tracing::warn!(
                    event_id = push.row.event.id,
                    %error,
                    "caldav push of an event failed"
                );
                synced
                    .calendar_error
                    .get_or_insert_with(|| push_error(push, error));
            }
        }
    }
    Ok(synced)
}

fn push_error(push: &PendingPush, error: CoreError) -> String {
    let detail = match error {
        CoreError::CalDav(message) => message,
        other => other.to_string(),
    };
    push_failure(push, &detail)
}

/// Why a calendar didn't sync, by its name. One without a name goes unnamed:
/// its address or id says nothing to a person.
pub(crate) fn sync_failure(name: Option<&str>, error: &CoreError) -> String {
    match name.map(str::trim) {
        Some(name) if !name.is_empty() => format!("{name}: {error}"),
        _ => error.to_string(),
    }
}

/// Settings lets users copy this diagnostic. Identify the calendar and
/// operation without including the event title or resource URL.
pub(crate) fn push_failure(push: &PendingPush, detail: &str) -> String {
    let (action, preposition) = if push.row.deleted {
        ("delete", "from")
    } else {
        ("upload", "to")
    };
    match push.calendar.display_name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => {
            format!("Could not {action} an event {preposition} {name} ({detail})")
        }
        _ => format!("Could not {action} an event ({detail})"),
    }
}

async fn push_row(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    account_id: i64,
    self_email: &str,
    push: &PendingPush,
) -> Result<()> {
    let calendar = &push.calendar;
    if push.row.deleted {
        return push_delete(db, bus, t, &push.row, calendar).await;
    }
    let mut newer = None;
    let mut apart = false;
    loop {
        let row = newer.as_ref().unwrap_or(&push.row);
        match put_row(db, bus, t, account_id, self_email, push, row, apart).await? {
            Put::Done => return Ok(()),
            Put::Taken if apart => {
                return Err(super::err("another event has this event's address"));
            }
            Put::Taken => apart = true,
            // Once a cycle: the edit went over the server's newer copy, and
            // a copy that changed again goes up at the next one.
            Put::Answered(_) if newer.is_some() => {
                return Err(super::err(format!(
                    "the server's copy of event {} keeps changing",
                    push.row.event.id
                )));
            }
            Put::Answered(row) => newer = Some(*row),
        }
    }
}

/// How a PUT of an event's edit went.
enum Put {
    Done,
    /// Refused, the server's copy having changed meanwhile only in its
    /// guests' answers, which the copy here then took, or in more when only
    /// answers heard here went up, which then go up over it (see
    /// [`take_answers`] and [`answers_refused`]): the event as it now reads,
    /// to go up over that copy.
    Answered(Box<SyncRow>),
    /// Another event has the address the new event was to get.
    Taken,
}

/// Whether the server, which doesn't find an event of `calendar`, doesn't
/// find the calendar either, as during an update. Nothing is known of the
/// event then, so its change waits.
async fn is_away(t: &dyn Transport, calendar: &Calendar) -> Result<bool> {
    let (status, _) = super::listing::ask(t, &calendar.url).await?;
    Ok(matches!(status, 404 | 410))
}

/// PUT the edit of `row` (see [`push_row`]), a new event with `apart` under a
/// name that no UID like its own has.
#[allow(clippy::too_many_arguments)]
async fn put_row(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    account_id: i64,
    self_email: &str,
    push: &PendingPush,
    row: &SyncRow,
    apart: bool,
) -> Result<Put> {
    let calendar = &push.calendar;

    // An event already on the server keeps its resource; a new one becomes a
    // <uid>.ics resource in the calendar it was routed to.
    let (href_path, if_match): (String, Option<String>) = match &row.caldav_href {
        Some(href) => (href.clone(), row.etag.clone()),
        None => {
            let name = resource_name(&row.ical_uid, apart);
            let path = match url::Url::parse(&calendar.url) {
                Ok(u) => format!("{}{name}.ics", u.path()),
                Err(_) => format!("{}{name}.ics", calendar.url),
            };
            (path, None)
        }
    };
    let calendar_id = calendar.id;
    let abs_url = super::discovery::resolve(&calendar.url, &href_path)?;

    let mut body = build_put_body(row, (!self_email.is_empty()).then_some(self_email));
    if !push.reminders.is_empty()
        && let Some(reminding) = with_reminders(&body, &row.ical_uid, &push.reminders)
    {
        body = reminding;
    }
    // The guests' answers heard here, which the copy keeps no older ones of.
    for (guest, answer) in &push.answers {
        if let Some(answered) = crate::calendar::with_partstat(&body, guest, answer) {
            body = answered;
        }
    }

    // Google knows no If-None-Match, so it would write over an event that has
    // the UID of one from a file.
    if row.caldav_href.is_none()
        && from_a_file(row)
        && super::google_calendar_id(&calendar.url).is_some()
    {
        let server = t.request("GET", &abs_url, None, &[], None).await?;
        if server.ok() {
            return resolve_conflict(db, bus, account_id, calendar_id, &href_path, row, server)
                .await;
        }
        if !matches!(server.status, 404 | 410) {
            return Err(super::err(format!("HTTP {}", server.status)));
        }
    }

    let headers: Vec<(&str, &str)> = match &if_match {
        Some(etag) => vec![("If-Match", etag.as_str())],
        None => vec![("If-None-Match", "*")],
    };
    let mut resp = t
        .request("PUT", &abs_url, None, &headers, Some(body.clone()))
        .await?;
    // A 412 on create means the UID already exists remotely. Handle it
    // like an update conflict.
    if resp.status == 412 || resp.status == 409 {
        let server = t.request("GET", &abs_url, None, &[], None).await?;
        if resp.status == 412
            && let Some(answered) = take_answers(db, row, &server, &push.answers).await?
        {
            return Ok(Put::Answered(Box::new(answered)));
        }
        if answers_alone(push, row) {
            let refused = Refused::Conflict(resp.status, &server);
            return answers_refused(db, bus, account_id, push, row, &href_path, refused).await;
        }
        return resolve_conflict(db, bus, account_id, calendar_id, &href_path, row, server).await;
    }
    if !resp.ok() {
        // A server error, or a refusal that asks to wait, is tried again at
        // the next sync.
        if answers_alone(push, row)
            && (400..500).contains(&resp.status)
            && !matches!(resp.status, 408 | 425 | 429)
            && !(matches!(resp.status, 404 | 410) && is_away(t, calendar).await?)
        {
            let refused = Refused::Status(resp.status);
            return answers_refused(db, bus, account_id, push, row, &href_path, refused).await;
        }
        return Err(super::err(format!("HTTP {}", resp.status)));
    }
    // Servers may omit the ETag on PUT; re-read it cheaply then.
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &abs_url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let (event_id, sequence) = (row.event.id, row.sequence);
    let etag = resp.etag.clone();
    let href = href_path.clone();
    let carried = push.carried_choice().map(<[i64]>::to_vec);
    db.write(move |conn| {
        repo::calendar::clear_dirty_set_etag(
            conn,
            event_id,
            sequence,
            calendar_id,
            &href,
            etag.as_deref(),
            &body,
        )?;
        if let Some(chosen) = &carried {
            repo::event_reminders::chosen_reached_server(conn, event_id, chosen, false)?;
        }
        Ok(())
    })
    .await?;
    Ok(Put::Done)
}

/// Whether the user's own event `row` came with its UID, rather than got one
/// here.
fn from_a_file(row: &SyncRow) -> bool {
    row.event.is_local && row.event.message_id.is_none() && !row.ical_uid.ends_with("@flectar-mail")
}

/// Whether `row` is an event from a file as it was imported, and isn't known
/// to be on its server. One without a calendar may be left of a calendar that
/// went.
pub(crate) fn only_imported(row: &SyncRow) -> bool {
    row.event.calendar_id.is_some()
        && row.caldav_href.is_none()
        && from_a_file(row)
        && row.edited.is_empty()
}

/// The event of `row` over `server`, the server's newer copy of it, which
/// refused its edit (HTTP 412), when the server changed that copy meanwhile
/// only in its guests' answers (see [`crate::calendar::edit::answered_meanwhile`]):
/// the copy here takes those answers, but for the ones heard here that go
/// up with the edit, `heard`, at the server's version, and the event as it
/// then reads goes up over it. None when the server changed anything else,
/// for a copy this app doesn't read, and for one that came without its
/// version (ETag), which only a newer copy might have by now.
async fn take_answers(
    db: &Db,
    row: &SyncRow,
    server: &DavResponse,
    heard: &[(String, String)],
) -> Result<Option<SyncRow>> {
    let (Some(mine), Some(_), Some(etag), true) = (
        row.ical_raw.as_deref(),
        row.caldav_href.as_deref(),
        server.etag.clone(),
        server.ok(),
    ) else {
        return Ok(None);
    };
    let was = row.server_raw.as_deref().unwrap_or(mine);
    let Some(copy) =
        crate::calendar::edit::answered_meanwhile(mine, was, &server.body, &row.ical_uid)
    else {
        return Ok(None);
    };
    let (event_id, now, heard) = (row.event.id, server.body.clone(), heard.to_vec());
    db.write(move |conn| {
        repo::calendar::take_answers(conn, event_id, &etag, &copy, &now, &heard)?;
        repo::calendar::sync_row_for(conn, event_id)
    })
    .await
}

/// Whether `row` goes up with the answers heard here alone, nothing of it
/// edited here (see [`PendingPush::answers`]).
fn answers_alone(push: &PendingPush, row: &SyncRow) -> bool {
    !push.answers.is_empty()
        && row.caldav_href.is_some()
        && row.edited.is_empty()
        && row.server_raw.is_none()
}

/// How the server refused answers that went up alone (see [`answers_refused`]).
enum Refused<'a> {
    /// HTTP 412 or 409, and the server's copy as it then read.
    Conflict(u16, &'a DavResponse),
    /// Any other client error.
    Status(u16),
}

/// What follows when the server refuses the answers heard here, which
/// `row` went up with alone (see [`answers_alone`]). A copy the server
/// changed meanwhile (HTTP 412) is taken as a pull would take it, and the
/// answers go up over it unless it was rescheduled meanwhile (see
/// [`repo::calendar::take_copy`]). An event the server no longer has goes,
/// as a pull would take it away. Any other refusal, such as a scheduling
/// server's of the organizer changing guests' answers (RFC 6638 §3.2.1),
/// leaves the answers here alone, and the event to the server's copy. No
/// copy of the user's own is kept apart, as one is of an edit (see
/// [`resolve_conflict`]).
async fn answers_refused(
    db: &Db,
    bus: &EventBus,
    account_id: i64,
    push: &PendingPush,
    row: &SyncRow,
    href: &str,
    refused: Refused<'_>,
) -> Result<Put> {
    enum Then {
        Remove,
        Take { etag: String, copy: String },
        Keep(u16),
    }
    let then = match refused {
        Refused::Conflict(_, server) if server.status == 404 => Then::Remove,
        Refused::Conflict(412, server) if server.ok() && server.etag.is_some() => Then::Take {
            etag: server.etag.clone().unwrap_or_default(),
            copy: server.body.clone(),
        },
        Refused::Conflict(status, _) | Refused::Status(status) => Then::Keep(status),
    };
    if let Then::Keep(status) = &then {
        tracing::warn!(
            event_id = row.event.id,
            status,
            "the server refused the answers to an event"
        );
    }
    let (calendar_id, href) = (push.calendar.id, href.to_owned());
    let (row, heard) = (row.clone(), push.answers.clone());
    let (newer, deleted) = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut deleted = Vec::new();
            let newer = match then {
                Then::Remove => {
                    deleted = repo::calendar::take_removal(&tx, &row, calendar_id, &href)?;
                    None
                }
                Then::Take { etag, copy } => repo::calendar::take_copy(
                    &tx,
                    account_id,
                    &row,
                    calendar_id,
                    &href,
                    &etag,
                    &copy,
                    &heard,
                )?,
                Then::Keep(_) => {
                    repo::calendar::keep_answers_here(&tx, &row)?;
                    None
                }
            };
            tx.commit()?;
            Ok((newer, deleted))
        })
        .await?;
    super::gone_dates::tell_deleted(bus, deleted);
    Ok(newer.map_or(Put::Done, |newer| Put::Answered(Box::new(newer))))
}

/// Answer an invitation in the user's copy on a CalDAV server: the copy as
/// this app last had it, with only the attendee's PARTSTAT changed, written
/// over that version (If-Match). For one occurrence (`occurrence`, its
/// RECURRENCE-ID) the answer goes on that occurrence's own VEVENT (RFC 6638
/// appendix B.7). A server that schedules (RFC 6638 §3.2.2.3) then tells the
/// organizer. When the copy changed on the server meanwhile, the next pull
/// brings it and the answer is tried again.
pub async fn put_partstat(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    attendee: &str,
    partstat: &str,
    occurrence: Option<i64>,
) -> Result<()> {
    let (Some(href), Some(raw)) = (row.caldav_href.as_deref(), row.ical_raw.as_deref()) else {
        return Err(super::err("the server's copy of the event isn't here yet"));
    };
    let body = match occurrence {
        Some(original) => crate::calendar::with_occurrence_partstat(
            raw,
            original,
            attendee,
            partstat,
            crate::models::now_ms(),
        ),
        None => crate::calendar::with_partstat(raw, attendee, partstat),
    }
    .ok_or_else(|| super::err("the server's copy doesn't list the invited address"))?;
    let url = super::discovery::resolve(&calendar.url, href)?;
    let headers: Vec<(&str, &str)> = match row.etag.as_deref() {
        Some(etag) => vec![("If-Match", etag)],
        None => Vec::new(),
    };
    let mut resp = t
        .request("PUT", &url, None, &headers, Some(body.clone()))
        .await?;
    if !resp.ok() {
        return Err(super::err(format!("PUT: HTTP {}", resp.status)));
    }
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let (event_id, sequence) = (row.event.id, row.sequence);
    let (calendar_id, href) = (calendar.id, href.to_string());
    let etag = resp.etag;
    db.write(move |conn| {
        repo::calendar::clear_dirty_set_etag(
            conn,
            event_id,
            sequence,
            calendar_id,
            &href,
            etag.as_deref(),
            &body,
        )
    })
    .await
}

/// Whether the series of `row` no longer has the occurrence `original` names,
/// by the copy here and by what its server has now. The copy may be older, as
/// answers go up before the calendar is read. When only the copy lacks it,
/// the next pull brings the server's, so that is an error to try again after.
pub(crate) async fn occurrence_gone(
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    original: i64,
) -> Result<bool> {
    let (Some(href), Some(raw)) = (row.caldav_href.as_deref(), row.ical_raw.as_deref()) else {
        return Ok(false);
    };
    if !crate::calendar::lacks_occurrence(raw, original) {
        return Ok(false);
    }
    let url = super::discovery::resolve(&calendar.url, href)?;
    let server = t.request("GET", &url, None, &[], None).await?;
    if !server.ok() {
        return Err(super::err(format!("GET: HTTP {}", server.status)));
    }
    // As from a network that answers with a page of its own.
    if !(crate::calendar::parse_ics(&server.body).iter()).any(|event| event.uid == row.ical_uid) {
        return Err(super::err("GET: the answer doesn't have the event"));
    }
    if !crate::calendar::lacks_occurrence(&server.body, original) {
        return Err(super::err("the server has a newer copy of the event"));
    }
    Ok(true)
}

/// Give the user's copy of an event on a CalDAV server the reminders chosen
/// for it, `minutes` before it starts: the copy as this app last had it,
/// with only its alarms changed (see [`with_reminders`]), written over that
/// version (If-Match). An edit still to go up goes over the new version.
/// When the copy changed on the server meanwhile, the next pull brings it
/// and the reminders are tried again.
pub async fn put_reminders(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    minutes: &[i64],
) -> Result<()> {
    let (Some(href), Some(raw)) = (row.caldav_href.as_deref(), row.ical_raw.as_deref()) else {
        return Err(super::err("the server's copy of the event isn't here yet"));
    };
    let Some(body) = with_reminders(raw, &row.ical_uid, minutes) else {
        // It reminds so already, as when it went up with them.
        return Ok(());
    };
    let url = super::discovery::resolve(&calendar.url, href)?;
    let headers: Vec<(&str, &str)> = match row.etag.as_deref() {
        Some(etag) => vec![("If-Match", etag)],
        None => Vec::new(),
    };
    let mut resp = t
        .request("PUT", &url, None, &headers, Some(body.clone()))
        .await?;
    if !resp.ok() {
        return Err(super::err(format!("PUT: HTTP {}", resp.status)));
    }
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let (event_id, etag) = (row.event.id, resp.etag);
    db.write(move |conn| repo::calendar::set_server_copy(conn, event_id, etag.as_deref(), &body))
        .await
}

/// Give the calendar at `url` the color `color` on its CalDAV server
/// (PROPPATCH, RFC 4918 §9.2). Whether the server took it: one may keep no
/// colors, or keep the user from changing a calendar shared with them. Any
/// other failure may pass, and is an error.
pub(crate) async fn put_color(t: &dyn Transport, url: &str, color: &str) -> Result<bool> {
    let body = super::xml::proppatch_color(color);
    let answer = t.request("PROPPATCH", url, None, &[], Some(body)).await?;
    // 207 says how it went for the property.
    let status = if answer.status == 207 {
        let items = super::xml::parse_multistatus(&answer.body)?.items;
        let failed = items.iter().find(|item| !(200..300).contains(&item.status));
        failed.or(items.first()).map_or(207, |item| item.status)
    } else {
        answer.status
    };
    match status {
        // One without an answer for the property doesn't say that it has it.
        207 => Err(super::err("PROPPATCH: no answer for the color")),
        200..300 => Ok(true),
        // A server says 409 of a value it doesn't take (RFC 4918 §9.2.1).
        403 | 405 | 409 | 501 => {
            tracing::warn!(status, "the CalDAV server refused the color of a calendar");
            Ok(false)
        }
        _ => Err(super::err(format!("PROPPATCH: HTTP {status}"))),
    }
}

/// Give the user's copy of a repeating event on a CalDAV server an
/// occurrence changed or deleted here (see [`QueuedOccurrence`]): the copy
/// as this app last had it, with that change written into it, over that
/// version (If-Match). The server's scheduling tells the event's guests
/// (RFC 6638 §3.2.1). Whether the copy changed.
///
/// When the copy changed on the server meanwhile, the next pull brings it
/// and the change is written into that version when it is tried again. A
/// change of a copy gone from the server is tried again until the pull finds
/// it gone and keeps the date. One without that occurrence any more fails
/// here, unless a conflict copy has it (see [`super::gone_dates`]).
pub(crate) async fn put_occurrence(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    queued: &QueuedOccurrence,
) -> Result<bool> {
    let (Some(href), Some(raw)) = (row.caldav_href.as_deref(), row.ical_raw.as_deref()) else {
        return Err(super::err("the server's copy of the event isn't here yet"));
    };
    // The copy here has the change already, unless a pull brought the
    // server's since: either way it goes up as `applied` reads.
    let google = super::google_calendar_id(&calendar.url).is_some();
    let Some(body) = queued.applied(raw, &row.ical_uid, google) else {
        return queued.gone(row);
    };
    let url = super::discovery::resolve(&calendar.url, href)?;
    let headers: Vec<(&str, &str)> = match row.etag.as_deref() {
        Some(etag) => vec![("If-Match", etag)],
        None => Vec::new(),
    };
    let mut resp = t
        .request("PUT", &url, None, &headers, Some(body.clone()))
        .await?;
    match resp.status {
        200..=299 => {}
        404 | 410 if is_away(t, calendar).await? => return Err(CoreError::Offline),
        404 | 410 => return queued.series_gone(row),
        _ => return Err(super::err(format!("PUT: HTTP {}", resp.status))),
    }
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let (event_id, etag) = (row.event.id, resp.etag);
    let (before, uid, queued) = (raw.to_owned(), row.ical_uid.clone(), queued.clone());
    db.write(move |conn| {
        // An edit made here while this went up, such as of the whole series,
        // stays in the copy: it was made over the copy this change went up
        // from, and it goes up next itself.
        let now = repo::calendar::sync_row_for(conn, event_id)?.and_then(|row| row.ical_raw);
        let copy = match now {
            Some(now) if now != before => queued.applied(&now, &uid, google).unwrap_or(now),
            _ => body,
        };
        repo::calendar::set_occurrence_copy(conn, event_id, etag.as_deref(), &copy)
    })
    .await?;
    Ok(true)
}

/// Tell a CalDAV server that a reminder of an event was dismissed or
/// snoozed here, for the user's other devices, where the server keeps that
/// for the user alone (see [`put_acknowledgement`]). Whether its copy
/// changed.
///
/// That is in the user's own calendars that the user may change and shares
/// with no one, asked once a cycle for each (`access`), since most servers
/// keep one copy of an event's alarms for everyone who sees it. Not in the
/// copy of a meeting the user organizes for others on a server that
/// schedules without a Schedule-Tag (RFC 6638 §3.2.10), which then sends
/// that copy to the attendees' copies again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acknowledge(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    principal_url: Option<&str>,
    organizes_for_others: bool,
    access: &mut HashMap<i64, Access>,
    ack: &Acknowledgement,
) -> Result<bool> {
    let Some(href) = row.caldav_href.as_deref() else {
        return Ok(false);
    };
    let allowed = match access.get(&calendar.id) {
        Some(allowed) => *allowed,
        None => {
            let allowed = super::discovery::access(t, &calendar.url, principal_url).await?;
            access.insert(calendar.id, allowed);
            allowed
        }
    };
    if !(allowed.writable && allowed.private) {
        return Ok(false);
    }
    if organizes_for_others {
        let url = super::discovery::resolve(&calendar.url, href)?;
        if !super::discovery::keeps_schedule_tag(t, &url).await? {
            return Ok(false);
        }
    }
    put_acknowledgement(db, t, row, calendar, ack).await
}

/// Whether the user organizes `event` for someone else, on a server that
/// schedules as `scheduling` says, or that wasn't asked yet: the user is its
/// organizer, by the account's address or one the server schedules for, and
/// someone else is invited.
pub fn organizes_for_others(
    event: &CalendarEvent,
    self_email: &str,
    scheduling: Option<&Scheduling>,
) -> bool {
    if scheduling.is_some_and(|scheduling| !scheduling.auto_schedule) {
        return false;
    }
    let own = |address: &str| {
        let address = address.trim();
        address.eq_ignore_ascii_case(self_email.trim())
            || scheduling.is_some_and(|scheduling| scheduling.answers_for(address))
    };
    event.organizer.as_deref().is_some_and(own)
        && event.attendees.iter().any(|attendee| !own(&attendee.email))
}

/// Tell the user's other devices, through the server's copy of an event,
/// that a reminder of it was dismissed or snoozed here (see
/// [`acknowledged`]), over the version this device has (If-Match). Whether
/// the copy changed.
///
/// When the copy changed on the server meanwhile, the next pull brings it
/// and this is tried again over it. A copy gone from the server has nothing
/// to tell, and one the server refuses keeps the dismissal on this device.
pub(crate) async fn put_acknowledgement(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
    ack: &Acknowledgement,
) -> Result<bool> {
    let (Some(href), Some(raw), Some(etag)) = (
        row.caldav_href.as_deref(),
        row.ical_raw.as_deref(),
        row.etag.as_deref(),
    ) else {
        return Err(super::err("the server's copy of the event isn't here yet"));
    };
    let Some(body) = acknowledged(raw, &row.ical_uid, ack) else {
        return Ok(false);
    };
    let url = super::discovery::resolve(&calendar.url, href)?;
    let mut resp = t
        .request("PUT", &url, None, &[("If-Match", etag)], Some(body.clone()))
        .await?;
    match resp.status {
        200..=299 => {}
        404 | 410 if is_away(t, calendar).await? => return Err(CoreError::Offline),
        404 | 410 => return Ok(false),
        // Changed meanwhile, or asked to wait.
        408 | 412 | 423 | 425 | 429 => {
            return Err(super::err(format!("PUT: HTTP {}", resp.status)));
        }
        400..=499 => {
            tracing::info!(
                event_id = row.event.id,
                status = resp.status,
                "the reminder stays dismissed on this device only"
            );
            return Ok(false);
        }
        _ => return Err(super::err(format!("PUT: HTTP {}", resp.status))),
    }
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let (event_id, etag) = (row.event.id, resp.etag);
    db.write(move |conn| repo::calendar::set_server_copy(conn, event_id, etag.as_deref(), &body))
        .await?;
    Ok(true)
}

/// Read the user's copy of an event again after it changed on the server
/// apart from CalDAV, as reminders set through Google Calendar's API do:
/// the event takes the server's version, and an edit still to go up goes
/// over it.
pub async fn reread_copy(
    db: &Db,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
) -> Result<()> {
    let Some(href) = row.caldav_href.clone() else {
        return Ok(());
    };
    let url = super::discovery::resolve(&calendar.url, &href)?;
    let mut resp = t.request("GET", &url, None, &[], None).await?;
    if !resp.ok() {
        return Err(super::err(format!("GET: HTTP {}", resp.status)));
    }
    if resp.etag.is_none()
        && let Ok(head) = t.request("HEAD", &url, None, &[], None).await
    {
        resp.etag = head.etag;
    }
    let Some(etag) = resp.etag else {
        return Err(super::err("GET: no ETag"));
    };
    let (account_id, calendar_id, event_id) = (row.event.account_id, calendar.id, row.event.id);
    let raw = resp.body;
    let google = super::google_calendar_id(&calendar.url).is_some();
    db.write(move |conn| {
        let events = crate::calendar::parse_ics_on(&raw, google);
        if let Some(master) = events
            .iter()
            .find(|event| event.recurrence_id_ms.is_none())
            .or_else(|| events.first())
        {
            repo::calendar::upsert_remote(
                conn,
                account_id,
                calendar_id,
                &href,
                &etag,
                &raw,
                master,
            )?;
        }
        repo::calendar::set_server_copy(conn, event_id, Some(&etag), &raw)
    })
    .await
}

async fn push_delete(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    row: &SyncRow,
    calendar: &Calendar,
) -> Result<()> {
    let event_id = row.event.id;
    let Some(href) = row.caldav_href.clone() else {
        // Never synced: nothing to delete remotely.
        db.write(move |conn| repo::calendar::deleted_on_server(conn, event_id))
            .await?;
        return Ok(());
    };
    let abs_url = super::discovery::resolve(&calendar.url, &href)?;
    let mut headers: Vec<(&str, &str)> = match &row.etag {
        Some(etag) => vec![("If-Match", etag.as_str())],
        None => vec![],
    };
    // Removing an invitation its organizer cancelled tells them nothing:
    // without this, a scheduling server may send a decline (RFC 6638 §8.1).
    // Deleting marks every row cancelled, so the server's copy says whether
    // the organizer did.
    let cancelled_by_organizer = row.ical_raw.as_deref().is_some_and(|raw| {
        parse_ics(raw)
            .iter()
            .any(|ev| ev.recurrence_id_ms.is_none() && ev.status.as_deref() == Some("CANCELLED"))
    });
    if !row.event.is_local && cancelled_by_organizer {
        headers.push(("Schedule-Reply", "F"));
    }
    let resp = t.request("DELETE", &abs_url, None, &headers, None).await?;
    match resp.status {
        s @ (404 | 410) if is_away(t, calendar).await? => Err(super::err(format!("HTTP {s}"))),
        200..=299 | 404 | 410 => {
            db.write(move |conn| repo::calendar::deleted_on_server(conn, event_id))
                .await?;
            Ok(())
        }
        412 => {
            // Server-side change since we tombstoned: server wins - undelete
            // locally, the next pull refreshes the row.
            db.write(move |conn| {
                conn.execute(
                    "UPDATE calendar_events
                     SET deleted = 0, dirty = 0, edited_fields = 0, status = NULL, etag = NULL
                     WHERE id = ?1",
                    rusqlite::params![event_id],
                )?;
                Ok(())
            })
            .await?;
            bus.emit(CoreEvent::CalendarConflict {
                event_id,
                summary: row.event.summary.clone(),
                kept: false,
            });
            Ok(())
        }
        s => Err(super::err(format!("HTTP {s}"))),
    }
}

/// What a conflict copy is called, with `{}` for its event's title, in the
/// app's language once that is known.
static CONFLICT_COPY: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Conflict copies made from now on are called as `words` say, which have `{}`
/// for their event's title.
pub fn name_conflict_copies(words: String) {
    *CONFLICT_COPY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(words);
}

fn conflict_copy_title(summary: Option<&str>) -> String {
    let words = CONFLICT_COPY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    titled_copy(words.as_deref(), summary.unwrap_or_default())
}

fn titled_copy(words: Option<&str>, title: &str) -> String {
    words
        // A translation without the title would name every copy the same.
        .filter(|words| words.contains("{}"))
        .unwrap_or("{} (conflict copy)")
        .replacen("{}", title, 1)
        .trim()
        .to_owned()
}

/// Keeps the user's version of `row`, an edit that a server's copy won over,
/// as a new event of its own that only this device has, titled as the
/// conflict copy it is.
pub(crate) fn keep_conflict_copy(tx: &rusqlite::Connection, row: &SyncRow) -> Result<()> {
    let conflict_uid = format!("{}-conflict-{}", row.ical_uid, now_ms());
    let conflict_id = repo::calendar::insert_local(
        tx,
        0,
        None,
        &conflict_uid,
        &conflict_copy_title(row.event.summary.as_deref()),
        row.event.location.as_deref(),
        row.event.description.as_deref(),
        row.event.join_url.as_deref(),
        row.event.url.as_deref(),
        row.event.organizer.as_deref().unwrap_or_default(),
        &row.event.attendees,
        row.event.starts_at,
        row.event.ends_at.unwrap_or(row.event.starts_at + 1_800_000),
        row.event.all_day,
    )?;
    let copy = crate::calendar::editor::detached_copy(
        &build_put_body(row, None),
        &row.ical_uid,
        &conflict_uid,
    );
    repo::calendar::set_series_copy(tx, conflict_id, &copy, row.event.rrule.as_deref())?;
    if let Some(minutes) = &row.chosen_reminders {
        repo::event_reminders::choose(tx, conflict_id, minutes)?;
    }
    Ok(())
}

/// 412/409 on PUT: replace the local row with `server`, the server's copy
/// as fetched then, and keep the user's version as a detached local-only
/// conflict copy. An event from a file that nobody edited here has nothing of
/// the user's to keep: the server had it before, or has it from here. A new
/// event stays as it is when `server` is another event.
async fn resolve_conflict(
    db: &Db,
    bus: &EventBus,
    account_id: i64,
    calendar_id: i64,
    href_path: &str,
    row: &SyncRow,
    server: DavResponse,
) -> Result<Put> {
    let event_id = row.event.id;
    let summary = row.event.summary.clone();
    if server.ok() && row.caldav_href.is_none() {
        let there = parse_ics(&server.body);
        if !there.is_empty() && there.iter().all(|event| event.uid != row.ical_uid) {
            return Ok(Put::Taken);
        }
    }

    let kept = if server.ok() {
        let ics = server.body;
        let etag = server.etag.unwrap_or_default();
        let href = href_path.to_string();
        let row2 = row.clone();
        db.write(move |conn| {
            // Until the server's copy can replace the original row, keep
            // the edit pending without making a new copy on every retry.
            let master = crate::calendar::parse_ics_on(&ics, row2.on_google)
                .into_iter()
                .find(|e| e.recurrence_id_ms.is_none())
                .ok_or_else(|| super::err("could not read the conflicting event"))?;
            let tx = conn.transaction()?;
            // Preserve the user's edit as a new local-only event first, also
            // one made since the event went up.
            let mine = if only_imported(&row2) {
                repo::calendar::sync_row_for(&tx, event_id)?.filter(|now| !only_imported(now))
            } else {
                Some(row2)
            };
            if let Some(mine) = &mine {
                keep_conflict_copy(&tx, mine)?;
            }
            // Then let the server version replace the original row, which a
            // new event finds by its calendar.
            tx.execute(
                "UPDATE calendar_events
                 SET dirty = 0, edited_fields = 0, deleted = 0, calendar_id = ?2
                 WHERE id = ?1",
                rusqlite::params![event_id, calendar_id],
            )?;
            repo::calendar::upsert_remote(
                &tx,
                account_id,
                calendar_id,
                &href,
                &etag,
                &ics,
                &master,
            )?;
            if mine.is_some() {
                super::gone_dates::kept_with_series(&tx, event_id)?;
            }
            tx.commit()?;
            Ok(mine.is_some())
        })
        .await?
    } else if server.status == 404 && row.caldav_href.is_some() {
        // Conflict on a resource that then vanished: keep ours, retry as create.
        db.write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET caldav_href = NULL, etag = NULL WHERE id = ?1",
                rusqlite::params![event_id],
            )?;
            Ok(())
        })
        .await?;
        return Ok(Put::Done);
    } else {
        return Err(super::err(format!(
            "could not fetch the conflicting event, HTTP {}",
            server.status
        )));
    };

    if kept {
        bus.emit(CoreEvent::CalendarConflict {
            event_id,
            summary,
            kept: true,
        });
    }
    Ok(Put::Done)
}

/// The name a new event gets on its server. UIDs that differ only in what a
/// name can't have get the same one, but not with `apart`.
fn resource_name(uid: &str, apart: bool) -> String {
    let name = sanitize_uid(uid);
    if !apart {
        return name;
    }
    let own: String = Sha256::digest(uid)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{name}-{own}")
}

/// Keeps what a URL takes as it is (RFC 3986 section 2.3), so that a server
/// which names an event by its UID, as Google does, is asked for that name.
fn sanitize_uid(uid: &str) -> String {
    uid.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '@') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Serialize the row as a calendar object (no METHOD - servers reject
/// scheduling methods on plain PUTs). The server's copy, when there is one,
/// gets only what changed here, so what other calendars wrote to it stays
/// (see [`edited`]). Otherwise the event is written from the row's fields.
pub fn build_put_body(row: &SyncRow, self_email: Option<&str>) -> String {
    if let Some(body) = edited_copy(row, self_email) {
        return body;
    }
    generated_body(&row_edit(row, self_email, false), row.ical_raw.as_deref())
}

/// The server's copy of the event `row` with the row's fields written into
/// it, as [`build_put_body`] sends it. None without a copy this app reads.
pub(crate) fn edited_copy(row: &SyncRow, self_email: Option<&str>) -> Option<String> {
    edited(row.ical_raw.as_deref()?, &row_edit(row, self_email, true))
}

/// The row's fields, to write into the server's copy, or `over_copy` into
/// the one it has.
fn row_edit<'a>(row: &'a SyncRow, self_email: Option<&str>, over_copy: bool) -> EventEdit<'a> {
    let ev = &row.event;
    let attendees = ev
        .attendees
        .iter()
        .map(|a| EditAttendee {
            email: &a.email,
            name: a.name.as_deref(),
            // Our own PARTSTAT reflects the local RSVP. The others answer
            // for themselves: the copy keeps their answers as the server
            // has them, never older ones heard here.
            partstat: if self_email.is_some_and(|me| me.eq_ignore_ascii_case(&a.email)) {
                ev.rsvp_status.as_deref().or(a.partstat.as_deref())
            } else if over_copy {
                None
            } else {
                a.partstat.as_deref()
            },
        })
        .collect();
    EventEdit {
        uid: &row.ical_uid,
        sequence: row.sequence,
        stamp_ms: now_ms(),
        starts_at: ev.starts_at,
        ends_at: ev.ends_at,
        all_day: ev.all_day,
        summary: ev.summary.as_deref(),
        location: ev.location.as_deref(),
        description: ev.description.as_deref(),
        // The event's web page. One made here has its meeting link there,
        // as its invitations do.
        url: ev.url.as_deref().or(own_meeting_link(
            ev.join_url.as_deref(),
            ev.location.as_deref(),
            ev.description.as_deref(),
        )
        .filter(|_| ev.is_local)),
        join_url: ev.join_url.as_deref(),
        status: ev.status.as_deref(),
        rrule: ev.rrule.as_deref(),
        organizer: ev.organizer.as_deref().filter(|o| !o.is_empty()),
        // A mail invitation's copy delegates scheduling to this app, which
        // answers by mail. An event of the calendar's own keeps its
        // scheduling parameters, even when it was created in another client.
        client_schedules: !ev.is_local && ev.message_id.is_some(),
        attendees,
        google: row.on_google,
    }
}

/// The event `edit` describes as a new calendar object. EXDATE lines,
/// meeting links, VALARM blocks and override VEVENTs come over verbatim
/// from `raw`, a server copy that [`edited`] couldn't read.
fn generated_body(edit: &EventEdit<'_>, raw: Option<&str>) -> String {
    let mut out = String::new();
    push_prop(&mut out, "BEGIN", "VCALENDAR");
    push_prop(
        &mut out,
        "PRODID",
        "-//FlectarMail//FlectarMail Calendar//EN",
    );
    push_prop(&mut out, "VERSION", "2.0");
    push_prop(&mut out, "BEGIN", "VEVENT");
    push_prop(&mut out, "UID", edit.uid);
    push_prop(&mut out, "DTSTAMP", &fmt_utc(edit.stamp_ms));
    push_prop(&mut out, "SEQUENCE", &edit.sequence.to_string());
    if edit.all_day {
        fold(
            &format!("DTSTART;VALUE=DATE:{}", fmt_utc_date(edit.starts_at)),
            &mut out,
        );
        fold(
            &format!(
                "DTEND;VALUE=DATE:{}",
                fmt_utc_date(edit.ends_at.unwrap_or(edit.starts_at + 86_400_000))
            ),
            &mut out,
        );
    } else {
        push_prop(&mut out, "DTSTART", &fmt_utc(edit.starts_at));
        push_prop(
            &mut out,
            "DTEND",
            &fmt_utc(edit.ends_at.unwrap_or(edit.starts_at + 1_800_000)),
        );
    }
    if let Some(s) = edit.summary {
        push_prop(&mut out, "SUMMARY", &escape(s));
    }
    if let Some(l) = edit.location {
        push_prop(&mut out, "LOCATION", &escape(l));
    }
    if let Some(d) = edit.description {
        push_prop(&mut out, "DESCRIPTION", &escape(d));
    }
    if let Some(url) = edit.url {
        push_prop(&mut out, "URL", url);
    }
    // The server's copy keeps its meeting links, carried over below, while
    // the event's link is the one they give. A link changed here replaces
    // them, as a video conference (RFC 7986 §5.11) unless it is the web page
    // or only written in the text.
    let links = raw.is_some_and(|raw| {
        crate::calendar::parse_ics_on(raw, edit.google)
            .into_iter()
            .find(|event| event.recurrence_id_ms.is_none())
            .is_some_and(|master| master.join_url.as_deref() == edit.join_url)
    });
    if !links
        && let Some(join_url) = own_meeting_link(edit.join_url, edit.location, edit.description)
        && edit.url != Some(join_url)
    {
        push_prop(&mut out, "CONFERENCE;VALUE=URI;FEATURE=VIDEO", join_url);
    }
    if let Some(st) = edit.status {
        push_prop(&mut out, "STATUS", st);
    }
    if let Some(r) = edit.rrule {
        push_prop(&mut out, "RRULE", r);
    }
    if let Some(o) = edit.organizer {
        // The copy of an invitation: this app sends its answers by mail, so
        // the server must not send its own (RFC 6638 §3.2.2.2).
        let agent = if edit.client_schedules {
            ";SCHEDULE-AGENT=CLIENT"
        } else {
            ""
        };
        fold(&format!("ORGANIZER{agent}:mailto:{o}"), &mut out);
    }
    for a in &edit.attendees {
        let ps = a.partstat.unwrap_or("NEEDS-ACTION");
        fold(
            &format!("ATTENDEE;PARTSTAT={ps}:mailto:{}", a.email),
            &mut out,
        );
    }
    // Carry-overs from the raw server copy.
    if let Some(raw) = raw {
        for chunk in preserved_chunks(raw, links) {
            out.push_str(&chunk);
        }
    }
    push_prop(&mut out, "END", "VEVENT");
    // Override VEVENTs ride outside the master.
    if let Some(raw) = raw {
        for block in override_vevents(raw) {
            out.push_str(&block);
        }
    }
    push_prop(&mut out, "END", "VCALENDAR");
    out
}

fn fmt_utc_date(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Utc
        .timestamp_millis_opt(ms)
        .earliest()
        .map(|d| d.format("%Y%m%d").to_string())
        .unwrap_or_default()
}

/// The EXDATE lines and VALARM blocks of the master VEVENT, and its
/// [`MEETING_LINKS`] when `links`, re-emitted verbatim, folded lines
/// included (each returned chunk ends with CRLF).
fn preserved_chunks(raw: &str, links: bool) -> Vec<String> {
    let mut in_master = false;
    let mut seen_recurrence_id = false;
    let mut master_lines: Vec<&str> = Vec::new();
    // Identify the master VEVENT (no RECURRENCE-ID) first.
    let mut depth_master_found = false;
    let mut current: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        if l.eq_ignore_ascii_case("BEGIN:VEVENT") {
            current = Vec::new();
            seen_recurrence_id = false;
            in_master = true;
            continue;
        }
        if l.eq_ignore_ascii_case("END:VEVENT") {
            if in_master && !seen_recurrence_id && !depth_master_found {
                master_lines = current.clone();
                depth_master_found = true;
            }
            in_master = false;
            continue;
        }
        if in_master {
            if l.to_ascii_uppercase().starts_with("RECURRENCE-ID") {
                seen_recurrence_id = true;
            }
            current.push(l);
        }
    }
    // Content lines with the lines they were folded into (RFC 5545 §3.1).
    let mut content_lines: Vec<String> = Vec::new();
    for l in master_lines {
        if l.starts_with([' ', '\t'])
            && let Some(last) = content_lines.last_mut()
        {
            last.push_str("\r\n");
            last.push_str(l);
        } else {
            content_lines.push(l.to_owned());
        }
    }
    let mut out = Vec::new();
    let mut alarm = String::new();
    for line in content_lines {
        let name = line
            .split([':', ';'])
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if !alarm.is_empty() {
            alarm.push_str(&line);
            alarm.push_str("\r\n");
            if line.eq_ignore_ascii_case("END:VALARM") {
                out.push(std::mem::take(&mut alarm));
            }
        } else if line.eq_ignore_ascii_case("BEGIN:VALARM") {
            alarm.push_str(&line);
            alarm.push_str("\r\n");
        } else if name == "EXDATE" || (links && MEETING_LINKS.contains(&name.as_str())) {
            out.push(format!("{line}\r\n"));
        }
    }
    out
}

/// Override VEVENT blocks (with RECURRENCE-ID), verbatim.
fn override_vevents(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut in_event = false;
    let mut has_rid = false;
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        if l.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            has_rid = false;
            current = vec![l.to_string()];
            continue;
        }
        if l.eq_ignore_ascii_case("END:VEVENT") {
            current.push(l.to_string());
            if in_event && has_rid {
                out.push(format!("{}\r\n", current.join("\r\n")));
            }
            in_event = false;
            continue;
        }
        if in_event {
            if l.to_ascii_uppercase().starts_with("RECURRENCE-ID") {
                has_rid = true;
            }
            current.push(l.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav::http::{DavResponse, MockTransport};
    use crate::caldav::sync::tests::seed_db;
    use crate::models::UpdateEventArgs;

    #[test]
    fn conflict_copies_are_named_in_the_apps_language() {
        assert_eq!(titled_copy(None, "Lunch"), "Lunch (conflict copy)");
        assert_eq!(titled_copy(None, ""), "(conflict copy)");
        let german = Some("{} (Konfliktkopie)");
        assert_eq!(titled_copy(german, "Lunch {}"), "Lunch {} (Konfliktkopie)");
        assert_eq!(
            titled_copy(Some("Konfliktkopie"), "Lunch"),
            "Lunch (conflict copy)"
        );
    }

    #[tokio::test]
    async fn a_calendars_color_goes_to_the_server_if_it_takes_it() {
        let url = "https://dav.example.com/home/work/";
        let answer = |status: u16, body: &str| DavResponse {
            status,
            body: body.into(),
            ..DavResponse::default()
        };
        let of_property = |status: &str| {
            let body = format!(
                "<d:multistatus xmlns:d=\"DAV:\" xmlns:a=\"http://apple.com/ns/ical/\"><d:response>\
                 <d:href>/home/work/</d:href><d:propstat><d:prop><a:calendar-color/></d:prop>\
                 <d:status>HTTP/1.1 {status}</d:status></d:propstat></d:response></d:multistatus>"
            );
            answer(207, &body)
        };
        let t = MockTransport::new(vec![
            of_property("200 OK"),
            answer(200, ""),
            of_property("403 Forbidden"),
            answer(403, ""),
            answer(405, ""),
            answer(409, ""),
            answer(501, ""),
        ]);
        for took in [true, true, false, false, false, false, false] {
            assert_eq!(put_color(&t, url, "#3b87e0").await.unwrap(), took);
        }
        let (method, to, body) = t.seen.lock().unwrap()[0].clone();
        assert_eq!((method.as_str(), to.as_str()), ("PROPPATCH", url));
        assert!(
            body.unwrap()
                .contains("<a:calendar-color>#3b87e0</a:calendar-color>")
        );
        // These may pass, so the user is told to try again.
        for failed in [
            answer(404, ""),
            answer(423, ""),
            answer(500, ""),
            answer(503, ""),
            answer(507, ""),
            of_property("423 Locked"),
            of_property("507 Insufficient Storage"),
            answer(207, "<d:multistatus xmlns:d=\"DAV:\"/>"),
        ] {
            let status = failed.status;
            let t = MockTransport::new(vec![failed]);
            assert!(put_color(&t, url, "#3b87e0").await.is_err(), "{status}");
        }
    }

    /// Route and push the seeded account's pending changes.
    async fn push_dirty(
        db: &Db,
        bus: &EventBus,
        t: &dyn Transport,
        account_id: i64,
        self_email: &str,
    ) -> Result<bool> {
        push_with_defaults(db, bus, t, account_id, self_email, &[])
            .await
            .map(|synced| synced.changed)
    }

    /// Route and push, with these default reminders.
    async fn push_with_defaults(
        db: &Db,
        bus: &EventBus,
        t: &dyn Transport,
        account_id: i64,
        self_email: &str,
        defaults: &[i64],
    ) -> Result<Synced> {
        let defaults = defaults.to_vec();
        let mut own = crate::db::repo::sender_identities::OwnAddresses::default();
        own.insert(self_email.to_owned());
        let routes = db
            .read(move |c| crate::caldav::route::pending(c, account_id, &defaults, &own))
            .await?;
        let pushes: Vec<PendingPush> = routes.pushes.into_values().flatten().collect();
        push_routed(db, bus, t, account_id, self_email, &pushes).await
    }

    async fn seed_synced_event(db: &Db) -> i64 {
        db.write(|c| {
            let ev = crate::calendar::IcsEvent {
                uid: "p1@server".into(),
                summary: Some("Server".into()),
                starts_at_ms: 1_000,
                ends_at_ms: Some(2_000),
                ..Default::default()
            };
            repo::calendar::upsert_remote(
                c,
                1,
                10,
                "/cal/me/work/p1.ics",
                "\"e0\"",
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:p1@server\r\nDTSTART:19700101T000001Z\r\nBEGIN:VALARM\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR",
                &ev,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        db.read(|c| {
            Ok(c.query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'p1@server'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap()
    }

    fn edit(db_id: i64) -> UpdateEventArgs {
        UpdateEventArgs {
            event_id: db_id,
            summary: "Edited".into(),
            description: None,
            location: None,
            join_url: None,
            starts_at: 5_000,
            ends_at: Some(6_000),
            all_day: false,
            attendees: vec![],
            notify: false,
            occurrence: None,
            series: false,
        }
    }

    #[tokio::test]
    async fn put_update_sends_if_match_and_clears_dirty() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = seed_synced_event(&db).await;
        db.write(move |c| repo::calendar::update_local_fields(c, &edit(id), &[]))
            .await
            .unwrap();

        let ok = DavResponse {
            dav: None,
            status: 204,
            etag: Some("\"e1\"".into()),
            body: String::new(),
        };
        let t = MockTransport::new(vec![ok]);
        assert!(
            push_dirty(&db, &bus, &t, 1, "me@example.com")
                .await
                .unwrap()
        );

        {
            let seen = t.seen.lock().unwrap();
            assert_eq!(seen[0].0, "PUT");
            assert!(seen[0].1.ends_with("/cal/me/work/p1.ics"));
            let body = seen[0].2.as_ref().unwrap();
            assert!(body.contains("SUMMARY:Edited"));
            assert!(body.contains("SEQUENCE:1"));
            assert!(!body.contains("METHOD"));
            assert!(body.contains("BEGIN:VALARM"), "alarm carried over");
        }
        {
            let headers = t.headers_seen.lock().unwrap();
            assert_eq!(
                headers[0].get("If-Match").map(String::as_str),
                Some("\"e0\"")
            );
        }

        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert!(!row.event.summary.is_none());
        assert_eq!(row.etag.as_deref(), Some("\"e1\""));
        assert!(
            db.read(|c| repo::calendar::dirty_rows(c, 1))
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A calendar from a server, with a time zone, an alarm and what
    /// other calendar apps keep in it.
    const SERVER_COPY: &str = "BEGIN:VCALENDAR\r\nPRODID:-//Example Corp//Calendar//EN\r\n\
        VERSION:2.0\r\nX-WR-CALNAME:Work\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\n\
        BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nDTSTART:19700329T020000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
        BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nDTSTART:19701025T030000\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\nUID:kept@server\r\nDTSTAMP:20261101T080000Z\r\nSEQUENCE:2\r\n\
        DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
        SUMMARY;LANGUAGE=es:Revisión\r\nCATEGORIES:Work\r\nX-MOZ-GENERATION:3\r\n\
        ORGANIZER;CN=Alice:mailto:alice@x\r\n\
        ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:bob@x\r\n\
        ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION:mailto:me@test.dev\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    /// The lines of `body` that no line of `SERVER_COPY` is.
    fn new_lines(body: &str) -> Vec<String> {
        let kept = unfolded(SERVER_COPY);
        unfolded(body)
            .into_iter()
            .filter(|line| !kept.contains(line))
            .collect()
    }

    #[tokio::test]
    async fn an_edit_keeps_what_other_calendars_wrote() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = db
            .write(|c| {
                let ev = parse_ics(SERVER_COPY).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/kept.ics",
                    "\"k0\"",
                    SERVER_COPY,
                    &ev,
                )?;
                // Made here, then opened in other calendar apps.
                c.execute(
                    "UPDATE calendar_events SET is_local = 1 WHERE ical_uid = 'kept@server'",
                    [],
                )?;
                let id: i64 = c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'kept@server'",
                    [],
                    |r| r.get(0),
                )?;
                let event = repo::calendar::get(c, id)?.unwrap();
                let mut args = edit(id);
                args.summary = event.summary.clone().unwrap();
                // An hour later, and half an hour longer.
                args.starts_at = event.starts_at + 3_600_000;
                args.ends_at = event.ends_at.map(|end| end + 5_400_000);
                repo::calendar::update_local_fields(c, &args, &event.attendees)?;
                Ok(event.id)
            })
            .await
            .unwrap();
        let ok = DavResponse {
            status: 204,
            etag: Some("\"k1\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![ok]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        let new = new_lines(&body);
        assert_eq!(new.len(), 4, "{new:?}");
        for line in [
            "SEQUENCE:3",
            "DTSTART;TZID=Europe/Madrid:20261102T110000",
            "DTEND;TZID=Europe/Madrid:20261102T123000",
        ] {
            assert!(
                new.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
        assert!(
            new.iter().any(|line| line.starts_with("DTSTAMP:")),
            "{body}"
        );
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.ical_raw.as_deref(), Some(body.as_str()));
    }

    #[tokio::test]
    async fn an_invitation_kept_from_mail_goes_up_as_it_came() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        // Answered from mail and kept in calendar 10: the invitation as
        // stored, with the answer in it.
        let invitation = crate::calendar::with_partstat(
            &crate::calendar::stored_form(SERVER_COPY),
            "me@test.dev",
            "ACCEPTED",
        )
        .unwrap();
        db.write(move |c| {
            let ev = parse_ics(&invitation).remove(0);
            c.execute(
                "INSERT INTO calendar_events
                    (account_id, message_id, calendar_id, ical_uid, method, summary, organizer,
                     attendees_json, starts_at, ends_at, rsvp_status, sequence, ical_raw, dirty)
                 VALUES (1, 7, 10, 'kept@server', 'REQUEST', ?1, 'alice@x', ?2, ?3, ?4,
                     'ACCEPTED', 2, ?5, 1)",
                rusqlite::params![
                    ev.summary,
                    serde_json::to_string(&serde_json::json!([
                        {"email": "bob@x", "name": "Doe, Bob", "partstat": "ACCEPTED"},
                        {"email": "me@test.dev", "partstat": "ACCEPTED"},
                    ]))?,
                    ev.starts_at_ms,
                    ev.ends_at_ms,
                    invitation,
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let created = DavResponse {
            status: 201,
            etag: Some("\"n1\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![created]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        let mut new = new_lines(&body);
        new.retain(|line| !line.starts_with("DTSTAMP:"));
        new.sort();
        assert_eq!(
            new,
            [
                "ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:me@test.dev",
                "ORGANIZER;CN=Alice;SCHEDULE-AGENT=CLIENT:mailto:alice@x",
            ],
            "{body}"
        );
        // An organizer's alarms stay theirs.
        assert!(!body.contains("VALARM"), "{body}");
    }

    #[tokio::test]
    async fn create_uses_if_none_match_on_default_calendar() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = db
            .write(|c| {
                repo::calendar::insert_local(
                    c,
                    1,
                    None,
                    "new-1@flectar-mail",
                    "Fresh",
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    1_000,
                    2_000,
                    false,
                )
            })
            .await
            .unwrap();
        db.write(move |c| repo::calendar::mark_dirty(c, id))
            .await
            .unwrap();

        let ok = DavResponse {
            dav: None,
            status: 201,
            etag: Some("\"n1\"".into()),
            body: String::new(),
        };
        let t = MockTransport::new(vec![ok]);
        assert!(
            push_dirty(&db, &bus, &t, 1, "me@example.com")
                .await
                .unwrap()
        );
        {
            let headers = t.headers_seen.lock().unwrap();
            assert_eq!(
                headers[0].get("If-None-Match").map(String::as_str),
                Some("*")
            );
        }
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.event.calendar_id, Some(10));
        assert!(
            row.caldav_href
                .as_deref()
                .unwrap()
                .ends_with("new-1@flectar-mail.ics")
        );
    }

    /// Two UIDs that differ only in what a resource's name can't have.
    #[tokio::test]
    async fn an_event_whose_name_another_one_has_gets_its_own() {
        let google = "https://apidata.googleusercontent.com/caldav/v2/me%40test.dev/events/";
        for (url, edited) in [(None, 0), (None, 1), (Some(google), 0)] {
            let (db, _dir) = seed_db().await;
            let bus = EventBus::new();
            let id = db
                .write(move |c| {
                    c.execute(
                        "UPDATE calendars SET url = COALESCE(?1, url) WHERE id = 10",
                        [url],
                    )?;
                    c.execute(
                        "INSERT INTO calendar_events
                            (account_id, calendar_id, ical_uid, summary, starts_at, is_local,
                             dirty, edited_fields)
                         VALUES (1, 10, 'a b@example.com', 'Mine', 1000, 1, 1, ?1)",
                        [edited],
                    )?;
                    Ok(c.last_insert_rowid())
                })
                .await
                .unwrap();
            let theirs = || {
                let mut there = status(200);
                there.body = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a-b@example.com\r\n\
                    SUMMARY:Theirs\r\nDTSTART:20270601T090000Z\r\nEND:VEVENT\r\n\
                    END:VCALENDAR\r\n"
                    .into();
                there
            };
            let t = MockTransport::new(if url.is_some() {
                vec![theirs(), status(404), put_answer(201)]
            } else {
                vec![put_answer(412), theirs(), put_answer(201)]
            });
            push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
            assert!(t.responses.lock().unwrap().is_empty());
            let row = row_of(&db, id).await;
            assert_eq!(row.event.summary.as_deref(), Some("Mine"));
            let (first, last) = {
                let seen = t.seen.lock().unwrap();
                (seen[0].1.clone(), seen[2].1.clone())
            };
            assert!(first.ends_with("/a-b@example.com.ics"), "{first}");
            assert_ne!(first, last);
            assert!(last.ends_with(&row.caldav_href.unwrap()), "{last}");
            let count: i64 = db
                .read(|c| {
                    let count = "SELECT COUNT(*) FROM calendar_events";
                    Ok(c.query_row(count, [], |row| row.get(0))?)
                })
                .await
                .unwrap();
            assert_eq!(count, 1);
        }
    }

    /// A server that takes its time over a deletion, during which the event is
    /// brought back.
    struct Slow {
        db: Db,
        answers: MockTransport,
    }

    #[async_trait::async_trait]
    impl Transport for Slow {
        fn follow_home_set(&self, home_set_url: &str) -> Result<()> {
            self.answers.follow_home_set(home_set_url)
        }

        async fn request(
            &self,
            method: &str,
            url: &str,
            depth: Option<&str>,
            extra: &[(&str, &str)],
            body: Option<String>,
        ) -> Result<DavResponse> {
            if method == "DELETE" {
                self.db
                    .write(|conn| {
                        conn.execute("UPDATE calendar_events SET deleted = 0, dirty = 1", [])?;
                        Ok(())
                    })
                    .await?;
            }
            self.answers.request(method, url, depth, extra, body).await
        }
    }

    fn status(status: u16) -> DavResponse {
        DavResponse {
            dav: None,
            status,
            etag: Some("\"n\"".into()),
            body: String::new(),
        }
    }

    #[tokio::test]
    async fn an_event_brought_back_while_its_deletion_goes_up_goes_up_again() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = seed_synced_event(&db).await;
        db.write(move |c| repo::calendar::mark_deleted(c, id))
            .await
            .unwrap();
        let t = Slow {
            db: db.clone(),
            answers: MockTransport::new(vec![status(204), status(201)]),
        };
        for _ in 0..2 {
            push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        }
        let asked: Vec<String> = t
            .answers
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect();
        assert_eq!(asked, ["DELETE", "PUT"]);
        let headers = t.answers.headers_seen.lock().unwrap()[1].clone();
        assert_eq!(headers.get("If-None-Match").map(String::as_str), Some("*"));
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert!(!row.deleted && row.caldav_href.is_some());
    }

    #[tokio::test]
    async fn google_is_asked_before_an_event_from_a_file_goes_up() {
        for (uid, asks, edited) in [
            ("trip_1~a@example.com", true, false),
            ("trip_1~a@example.com", true, true),
            ("trip@flectar-mail", false, false),
        ] {
            let (db, _dir) = seed_db().await;
            let bus = EventBus::new();
            db.write(move |c| {
                c.execute(
                    "UPDATE calendars SET url =
                     'https://apidata.googleusercontent.com/caldav/v2/me%40test.dev/events/'
                     WHERE id = 10",
                    [],
                )?;
                c.execute(
                    "INSERT INTO calendar_events
                        (account_id, calendar_id, ical_uid, summary, starts_at, ends_at,
                         is_local, dirty, edited_fields)
                     VALUES (1, 10, ?1, 'Mine', 1000, 2000, 1, 1, ?2)",
                    rusqlite::params![
                        uid,
                        if edited {
                            repo::calendar::EditedFields::ALL.bits()
                        } else {
                            0
                        }
                    ],
                )?;
                Ok(())
            })
            .await
            .unwrap();
            let mut there = status(200);
            there.body = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:Theirs\r\n\
                 DTSTART:20270601T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            // It can't say, then it has one, or it takes the event at once.
            let t = MockTransport::new(if asks {
                vec![status(500), there]
            } else {
                vec![status(201)]
            });
            for _ in 0..if asks { 2 } else { 1 } {
                push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
            }
            let name = format!("/{uid}.ics");
            assert!(t.seen.lock().unwrap().iter().all(|s| s.1.ends_with(&name)));
            let asked: Vec<String> = t.seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
            let titles: Vec<String> = db
                .read(|c| {
                    Ok(
                        c.prepare("SELECT summary FROM calendar_events ORDER BY calendar_id")?
                            .query_map([], |row| row.get(0))?
                            .collect::<rusqlite::Result<_>>()?,
                    )
                })
                .await
                .unwrap();
            if asks {
                assert_eq!(asked, ["GET", "GET"]);
                // Only an edit made here is anything to keep beside it.
                let both: &[&str] = &["Mine (conflict copy)", "Theirs"];
                assert_eq!(titles, if edited { both } else { &both[1..] });
            } else {
                assert_eq!(asked, ["PUT"]);
                assert_eq!(titles, ["Mine"]);
            }
        }
    }

    #[tokio::test]
    async fn conflict_412_keeps_both_versions() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = seed_synced_event(&db).await;
        db.write(move |c| {
            let mut args = edit(id);
            args.description = Some("My agenda".into());
            repo::calendar::update_local_fields(c, &args, &[])?;
            crate::event_editor::apply_in(
                c,
                id,
                None,
                &crate::calendar::editor::EventEditorPatch {
                    categories: Some(vec!["Keep my edit".into()]),
                    html: Some("<p><b>My agenda</b></p>".into()),
                    rrule: Some("FREQ=WEEKLY;COUNT=4".into()),
                    reminders: Some(vec![5, 60]),
                    zones: None,
                },
            )
        })
        .await
        .unwrap();

        let precondition = DavResponse {
            dav: None,
            status: 412,
            etag: None,
            body: String::new(),
        };
        let server_copy = DavResponse {
            dav: None,
            status: 200,
            etag: Some("\"srv\"".into()),
            body: "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:p1@server\r\nSUMMARY:Server truth\r\nDTSTART:20260801T090000Z\r\nDTEND:20260801T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR".into(),
        };
        let t = MockTransport::new(vec![precondition, server_copy]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();

        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 2, "server row + conflict copy");
        let summaries: Vec<_> = events.iter().filter_map(|e| e.summary.clone()).collect();
        assert!(summaries.iter().any(|s| s == "Server truth"));
        assert!(summaries.iter().any(|s| s.contains("(conflict copy)")));
        let conflict = events
            .iter()
            .find(|e| {
                e.summary
                    .as_deref()
                    .is_some_and(|s| s.contains("(conflict copy)"))
            })
            .unwrap();
        assert_eq!(
            conflict.account_id, 0,
            "a conflict copy never returns to the server"
        );
        assert_eq!(conflict.rrule.as_deref(), Some("FREQ=WEEKLY;COUNT=4"));
        let conflict_id = conflict.id;
        db.read(move |c| {
            let row = repo::calendar::sync_row_for(c, conflict_id)?.unwrap();
            let details = crate::calendar::editor::read(
                row.ical_raw.as_deref().unwrap(),
                &row.ical_uid,
                None,
            );
            assert_eq!(details.categories, vec!["Keep my edit"]);
            assert!(details.html.unwrap().contains("<b>My agenda</b>"));
            assert_eq!(row.chosen_reminders, Some(vec![5, 60]));
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            db.read(|c| repo::calendar::dirty_rows(c, 1))
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A meeting the user organizes, as its calendar's server has it.
    const MEETING: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example Corp//Calendar//EN\r\n\
        BEGIN:VEVENT\r\nUID:meeting@server\r\nDTSTAMP:20261101T080000Z\r\nSEQUENCE:1\r\n\
        DTSTART:20261102T100000Z\r\nDTEND:20261102T110000Z\r\nSUMMARY:Review\r\n\
        ORGANIZER;CN=Me:mailto:me@test.dev\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev\r\n\
        ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@x\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    /// [`MEETING`] as its server writes it once Bob answered `partstat`:
    /// his answer, how it was delivered, and a new stamp.
    fn answered(partstat: &str) -> String {
        MEETING
            .replace(
                "ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@x",
                &format!("ATTENDEE;CN=Bob;PARTSTAT={partstat};SCHEDULE-STATUS=2.0:mailto:bob@x"),
            )
            .replace("DTSTAMP:20261101T080000Z", "DTSTAMP:20261103T090000Z")
    }

    /// [`MEETING`] in calendar 10 at version "m0", then edited here: an
    /// hour later, under another title.
    async fn edited_meeting(db: &Db) -> i64 {
        db.write(|c| {
            let ev = parse_ics(MEETING).remove(0);
            repo::calendar::upsert_remote(
                c,
                1,
                10,
                "/cal/me/work/meeting.ics",
                "\"m0\"",
                MEETING,
                &ev,
            )?;
            let id: i64 = c.query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'meeting@server'",
                [],
                |r| r.get(0),
            )?;
            let event = repo::calendar::get(c, id)?.unwrap();
            let mut args = edit(id);
            args.summary = "Review moved".into();
            args.starts_at = event.starts_at + 3_600_000;
            args.ends_at = event.ends_at.map(|end| end + 3_600_000);
            repo::calendar::update_local_fields(c, &args, &event.attendees)?;
            Ok(id)
        })
        .await
        .unwrap()
    }

    fn server_copy(body: String, etag: &str) -> DavResponse {
        DavResponse {
            status: 200,
            etag: Some(etag.into()),
            body,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn an_edit_refused_for_answers_given_meanwhile_goes_up_with_them() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = edited_meeting(&db).await;
        let t = MockTransport::new(vec![
            put_answer(412),
            server_copy(answered("ACCEPTED"), "\"m1\""),
            DavResponse {
                status: 204,
                etag: Some("\"m2\"".into()),
                ..Default::default()
            },
        ]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET", "PUT"]);
        let if_match: Vec<_> = t
            .headers_seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|headers| headers.get("If-Match").cloned())
            .collect();
        assert_eq!(if_match, ["\"m0\"", "\"m1\""]);
        let body = t.seen.lock().unwrap()[2].2.clone().unwrap();
        let lines = unfolded(&body);
        for line in [
            "SUMMARY:Review moved",
            "DTSTART:20261102T110000Z",
            "DTEND:20261102T120000Z",
            "ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED;SCHEDULE-STATUS=2.0:mailto:bob@x",
        ] {
            assert!(
                lines.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
        let row = row_of(&db, id).await;
        assert_eq!(row.etag.as_deref(), Some("\"m2\""));
        assert_eq!(row.ical_raw.as_deref(), Some(body.as_str()));
        assert_eq!(row.server_raw, None);
        let bob = row
            .event
            .attendees
            .iter()
            .find(|a| a.email == "bob@x")
            .unwrap();
        assert_eq!(bob.partstat.as_deref(), Some("ACCEPTED"));
        // No conflict: one event, and nothing left to push.
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert!(
            db.read(|c| repo::calendar::dirty_rows(c, 1))
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// [`MEETING`] with Carol invited too, in calendar 10 at version "m0" on
    /// a server that doesn't schedule, where Bob's answer `partstat` was
    /// then heard by mail.
    async fn answered_by_mail(db: &Db, partstat: &str) -> i64 {
        let reply = format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:meeting@server\r\n\
             SEQUENCE:1\r\nDTSTAMP:20261103T080000Z\r\nORGANIZER:mailto:me@test.dev\r\n\
             ATTENDEE;PARTSTAT={partstat}:mailto:bob@x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        db.write(move |c| {
            c.execute(
                "UPDATE calendar_connections
                 SET auto_schedule = 0, schedule_addresses = '[]', schedule_checked_at = 1
                 WHERE id = 1",
                [],
            )?;
            let team = team();
            let ev = parse_ics(&team).remove(0);
            repo::calendar::upsert_remote(
                c,
                1,
                10,
                "/cal/me/work/meeting.ics",
                "\"m0\"",
                &team,
                &ev,
            )?;
            let mut own = crate::db::repo::sender_identities::OwnAddresses::default();
            own.insert("me@test.dev".into());
            repo::calendar::apply_invitation(
                c,
                1,
                77,
                &reply,
                &own,
                repo::calendar::NewEvents::Hold,
                repo::calendar::Originator {
                    email: "bob@x",
                    trusted: true,
                },
            )?;
            Ok(c.query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'meeting@server'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap()
    }

    /// [`MEETING`] with Carol invited too.
    fn team() -> String {
        MEETING.replace(
            "END:VEVENT",
            "ATTENDEE;CN=Carol;PARTSTAT=NEEDS-ACTION:mailto:carol@x\r\nEND:VEVENT",
        )
    }

    /// The guests' answers as the event here has them.
    async fn answers_here(db: &Db, id: i64) -> Vec<(String, Option<String>)> {
        row_of(db, id)
            .await
            .event
            .attendees
            .into_iter()
            .map(|guest| (guest.email, guest.partstat))
            .collect()
    }

    async fn events_and_waiting(db: &Db) -> (usize, usize) {
        db.read(|c| {
            Ok((
                repo::calendar::list_range(c, 0, i64::MAX / 2)?.len(),
                repo::calendar::dirty_rows(c, 1)?.len(),
            ))
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_answer_heard_by_mail_goes_up_to_the_servers_copy() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        // It waits to go up, as an edit does.
        assert_eq!(events_and_waiting(&db).await, (1, 1));
        let t = MockTransport::new(vec![put_answer(204)]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT"]);
        let if_match = t.headers_seen.lock().unwrap()[0].get("If-Match").cloned();
        assert_eq!(if_match.as_deref(), Some("\"m0\""));
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        let lines = unfolded(&body);
        // Only Bob's answer changed; the rest stays as the server wrote it.
        for line in [
            "ATTENDEE;CN=Bob;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@x",
            "ATTENDEE;CN=Carol;PARTSTAT=NEEDS-ACTION:mailto:carol@x",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev",
            "ORGANIZER;CN=Me:mailto:me@test.dev",
            "SUMMARY:Review",
            "SEQUENCE:1",
        ] {
            assert!(
                lines.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
        let row = row_of(&db, id).await;
        assert_eq!(row.ical_raw.as_deref(), Some(body.as_str()));
        assert_eq!(events_and_waiting(&db).await, (1, 0));
        assert!(
            answers_here(&db, id)
                .await
                .contains(&("bob@x".into(), Some("ACCEPTED".into())))
        );
    }

    #[tokio::test]
    async fn an_answer_heard_by_mail_goes_up_over_answers_given_meanwhile() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        // Carol answered through the server meanwhile.
        let carol_answered = team()
            .replace(
                "ATTENDEE;CN=Carol;PARTSTAT=NEEDS-ACTION:mailto:carol@x",
                "ATTENDEE;CN=Carol;PARTSTAT=DECLINED:mailto:carol@x",
            )
            .replace("DTSTAMP:20261101T080000Z", "DTSTAMP:20261103T090000Z");
        let t = MockTransport::new(vec![
            put_answer(412),
            server_copy(carol_answered, "\"m1\""),
            put_answer(204),
        ]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET", "PUT"]);
        let body = t.seen.lock().unwrap()[2].2.clone().unwrap();
        let lines = unfolded(&body);
        for line in [
            "ATTENDEE;CN=Bob;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@x",
            "ATTENDEE;CN=Carol;PARTSTAT=DECLINED:mailto:carol@x",
        ] {
            assert!(
                lines.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
        let answers = answers_here(&db, id).await;
        assert!(answers.contains(&("bob@x".into(), Some("ACCEPTED".into()))));
        assert!(answers.contains(&("carol@x".into(), Some("DECLINED".into()))));
        assert_eq!(events_and_waiting(&db).await, (1, 0));
    }

    #[tokio::test]
    async fn an_answer_heard_by_mail_goes_up_over_a_copy_changed_meanwhile() {
        // Its description reads as its calendar has it: as written, or as
        // Google writes it on a calendar on Google, whatever its PRODID.
        for (calendar_url, description) in [
            (None, "Bring <b>slides</b> &amp; notes"),
            (
                Some("https://apidata.googleusercontent.com/caldav/v2/me%40gmail.com/events/"),
                "Bring slides & notes",
            ),
        ] {
            changed_meanwhile(calendar_url, description).await;
        }
    }

    async fn changed_meanwhile(calendar_url: Option<&'static str>, description: &str) {
        let (db, _dir) = seed_db().await;
        if let Some(url) = calendar_url {
            db.write(move |c| {
                c.execute("UPDATE calendars SET url = ?1 WHERE id = 10", [url])?;
                Ok(())
            })
            .await
            .unwrap();
        }
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        // The event was renamed in another calendar meanwhile. Nothing was
        // edited here, so no copy of it is kept apart.
        let renamed = team()
            .replace(
                "SUMMARY:Review",
                "SUMMARY:Review in room 4\r\nDESCRIPTION:Bring <b>slides</b> &amp\\; notes",
            )
            .replace("DTSTAMP:20261101T080000Z", "DTSTAMP:20261103T090000Z");
        let t = MockTransport::new(vec![
            put_answer(412),
            server_copy(renamed, "\"m1\""),
            put_answer(204),
        ]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET", "PUT"]);
        let if_match: Vec<_> = t
            .headers_seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|headers| headers.get("If-Match").cloned())
            .collect();
        assert_eq!(if_match, ["\"m0\"", "\"m1\""]);
        let body = t.seen.lock().unwrap()[2].2.clone().unwrap();
        let lines = unfolded(&body);
        for line in [
            "SUMMARY:Review in room 4",
            "ATTENDEE;CN=Bob;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@x",
        ] {
            assert!(
                lines.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
        let row = row_of(&db, id).await;
        assert_eq!(row.event.summary.as_deref(), Some("Review in room 4"));
        assert_eq!(row.event.description.as_deref(), Some(description));
        assert_eq!(row.etag.as_deref(), Some("\"k2\""));
        assert!(
            answers_here(&db, id)
                .await
                .contains(&("bob@x".into(), Some("ACCEPTED".into())))
        );
        assert_eq!(events_and_waiting(&db).await, (1, 0));
    }

    #[tokio::test]
    async fn an_answer_heard_by_mail_to_an_event_rescheduled_meanwhile_stays_down() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        // Moved to another day in another calendar, which asks everyone anew.
        let moved = team()
            .replace("SEQUENCE:1", "SEQUENCE:2")
            .replace("DTSTART:20261102T100000Z", "DTSTART:20261103T100000Z")
            .replace("DTEND:20261102T110000Z", "DTEND:20261103T110000Z");
        let t = MockTransport::new(vec![put_answer(412), server_copy(moved, "\"m1\"")]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert_eq!(methods(&t), ["PUT", "GET"]);
        let row = row_of(&db, id).await;
        assert_eq!(row.sequence, 2);
        assert_eq!(row.etag.as_deref(), Some("\"m1\""));
        assert!(
            answers_here(&db, id)
                .await
                .contains(&("bob@x".into(), Some("NEEDS-ACTION".into())))
        );
        assert_eq!(events_and_waiting(&db).await, (1, 0));
    }

    #[tokio::test]
    async fn an_answer_heard_by_mail_to_an_event_removed_meanwhile_goes_with_it() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        answered_by_mail(&db, "ACCEPTED").await;
        // Deleted in another calendar meanwhile: the answer doesn't put it
        // back.
        let gone = DavResponse {
            status: 404,
            ..Default::default()
        };
        let t = MockTransport::new(vec![put_answer(412), gone]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET"]);
        assert_eq!(events_and_waiting(&db).await.0, 0);
        let t = MockTransport::new(vec![]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(methods(&t).is_empty());
    }

    /// The date of a series changed here stays when an answer finds the series
    /// gone (#2059).
    #[tokio::test]
    async fn an_answer_to_a_series_removed_meanwhile_leaves_the_dates_changed_here() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        db.write(move |c| {
            c.execute(
                "UPDATE calendar_events SET rrule = 'FREQ=DAILY;COUNT=3',
                     ical_raw = replace(ical_raw, 'END:VEVENT',
                         'RRULE:FREQ=DAILY;COUNT=3' || char(13, 10) || 'END:VEVENT')
                 WHERE id = ?1",
                [id],
            )?;
            let occurrence = repo::calendar::get(c, id)?.unwrap().starts_at;
            let payload = serde_json::json!({
                "eventId": id, "occurrence": occurrence, "at": 1,
                "change": {"summary": "Outside"},
            });
            let kind = crate::caldav::task::OCCURRENCE_KIND;
            repo::actions::enqueue(c, 1, kind, None, None, &payload, None)?;
            Ok(())
        })
        .await
        .unwrap();
        let gone = DavResponse {
            status: 404,
            ..Default::default()
        };
        let t = MockTransport::new(vec![put_answer(412), gone]);
        let mut told = bus.subscribe();
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET"]);
        assert!(matches!(
            told.try_recv(),
            Ok(CoreEvent::ChangedSeriesDeleted { event_id, .. }) if event_id == id
        ));
        let titles: Vec<String> = db
            .read(|c| {
                Ok(c.prepare("SELECT summary FROM calendar_events")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap();
        assert_eq!(titles, ["Outside (conflict copy)"]);
    }

    #[tokio::test]
    async fn answers_the_server_refuses_stay_here() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        // A server error is tried again at the next sync.
        let t = MockTransport::new(vec![put_answer(503)]);
        assert!(!push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(events_and_waiting(&db).await, (1, 1));
        // A refusal, as from a server that takes in its guests' answers
        // itself, leaves them here, and the event to the server's copy,
        // which pulls then bring again.
        let t = MockTransport::new(vec![put_answer(403)]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT"]);
        assert_eq!(events_and_waiting(&db).await, (1, 0));
        assert!(
            answers_here(&db, id)
                .await
                .contains(&("bob@x".into(), Some("ACCEPTED".into())))
        );
    }

    #[tokio::test]
    async fn an_edit_made_while_an_answer_goes_up_stays_to_go_up() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = answered_by_mail(&db, "ACCEPTED").await;
        let mut own = crate::db::repo::sender_identities::OwnAddresses::default();
        own.insert("me@test.dev".into());
        let routes = db
            .read(move |c| crate::caldav::route::pending(c, 1, &[], &own))
            .await
            .unwrap();
        let pushes: Vec<PendingPush> = routes.pushes.into_values().flatten().collect();
        // Renamed here while the answer goes up to a copy the server changed
        // meanwhile.
        db.write(move |c| {
            c.execute(
                "UPDATE calendar_events SET summary = 'Mine', edited_fields = ?2,
                     sequence = sequence + 1, dirty = 1
                 WHERE id = ?1",
                rusqlite::params![id, repo::calendar::EditedFields::SUMMARY.bits()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let renamed = team()
            .replace("SUMMARY:Review", "SUMMARY:Review in room 4")
            .replace("DTSTAMP:20261101T080000Z", "DTSTAMP:20261103T090000Z");
        let t = MockTransport::new(vec![put_answer(412), server_copy(renamed, "\"m1\"")]);
        push_routed(&db, &bus, &t, 1, "me@test.dev", &pushes)
            .await
            .unwrap();
        assert_eq!(methods(&t), ["PUT", "GET"]);
        // The edit stays as it is, to go up as edits do.
        let row = row_of(&db, id).await;
        assert_eq!(row.event.summary.as_deref(), Some("Mine"));
        assert_eq!(row.etag.as_deref(), Some("\"m0\""));
        assert_eq!(events_and_waiting(&db).await, (1, 1));
    }

    #[tokio::test]
    async fn answers_that_keep_coming_wait_for_the_next_sync() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = edited_meeting(&db).await;
        let t = MockTransport::new(vec![
            put_answer(412),
            server_copy(answered("TENTATIVE"), "\"m1\""),
            put_answer(412),
            server_copy(answered("ACCEPTED"), "\"m2\""),
        ]);
        assert!(!push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(methods(&t), ["PUT", "GET", "PUT", "GET"]);
        // The edit waits, over the latest answers.
        let row = row_of(&db, id).await;
        assert_eq!(row.etag.as_deref(), Some("\"m2\""));
        assert_eq!(row.event.summary.as_deref(), Some("Review moved"));
        let bob = row
            .event
            .attendees
            .iter()
            .find(|a| a.email == "bob@x")
            .unwrap();
        assert_eq!(bob.partstat.as_deref(), Some("ACCEPTED"));
        assert_eq!(
            db.read(|c| repo::calendar::dirty_rows(c, 1))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn an_unreadable_conflict_leaves_one_pending_edit_and_reports_the_failure() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let mut events = bus.subscribe();
        let id = edited_meeting(&db).await;

        for (response, detail) in [
            (put_answer(503), "HTTP 503"),
            (
                server_copy("not a calendar".into(), "\"m1\""),
                "could not read",
            ),
        ] {
            let t = MockTransport::new(vec![put_answer(412), response]);
            let synced = push_with_defaults(&db, &bus, &t, 1, "me@test.dev", &[])
                .await
                .unwrap();
            assert_eq!(methods(&t), ["PUT", "GET"]);
            assert!(!synced.changed);
            assert!(synced.calendar_error.unwrap().contains(detail));
            assert_eq!(events_and_waiting(&db).await, (1, 1));
            assert_eq!(row_of(&db, id).await.etag.as_deref(), Some("\"m0\""));
            assert!(events.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn an_edit_refused_for_other_changes_keeps_both_versions() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        edited_meeting(&db).await;
        let moved = answered("ACCEPTED").replace("SUMMARY:Review", "SUMMARY:Review by others");
        let t = MockTransport::new(vec![put_answer(412), server_copy(moved, "\"m1\"")]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert_eq!(methods(&t), ["PUT", "GET"]);
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        let summaries: Vec<_> = events.iter().filter_map(|e| e.summary.clone()).collect();
        assert_eq!(summaries.len(), 2, "{summaries:?}");
        assert!(summaries.iter().any(|s| s == "Review by others"));
        assert!(summaries.iter().any(|s| s.contains("(conflict copy)")));
    }

    /// An event without a calendar that the server has after all, as when
    /// the answer to its first copy got lost, becomes the server's.
    #[tokio::test]
    async fn a_new_event_the_server_has_already_leaves_one_conflict_copy() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let mut told = bus.subscribe();
        let id = db
            .write(|c| {
                c.execute(
                    "INSERT INTO calendar_events
                     (account_id, ical_uid, summary, starts_at, is_local, dirty)
                     VALUES (1, 'meeting@server', 'Mine', 1000, 1, 1)",
                    [],
                )?;
                Ok(c.last_insert_rowid())
            })
            .await
            .unwrap();
        let t = MockTransport::new(vec![put_answer(412), server_copy(MEETING.into(), "\"m1\"")]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        let row = row_of(&db, id).await;
        assert_eq!(row.event.calendar_id, Some(10));
        assert_eq!(row.etag.as_deref(), Some("\"m1\""));
        assert!(events.iter().any(|event| {
            event.id != id && event.summary.as_deref() == Some("Mine (conflict copy)")
        }));
        assert!(matches!(
            told.try_recv(),
            Ok(CoreEvent::CalendarConflict { event_id, kept: true, .. }) if event_id == id
        ));
    }

    #[tokio::test]
    async fn an_edit_keeps_the_answers_the_server_has() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let accepted = answered("ACCEPTED");
        let id = db
            .write(move |c| {
                let ev = parse_ics(&accepted).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/meeting.ics",
                    "\"m1\"",
                    &accepted,
                    &ev,
                )?;
                let id: i64 = c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'meeting@server'",
                    [],
                    |r| r.get(0),
                )?;
                // An older answer heard here, by mail.
                let mut event = repo::calendar::get(c, id)?.unwrap();
                for attendee in &mut event.attendees {
                    if attendee.email == "bob@x" {
                        attendee.partstat = Some("DECLINED".into());
                    }
                }
                let mut args = edit(id);
                args.summary = "Review moved".into();
                args.starts_at = event.starts_at;
                args.ends_at = event.ends_at;
                repo::calendar::update_local_fields(c, &args, &event.attendees)?;
                Ok(id)
            })
            .await
            .unwrap();
        let t = MockTransport::new(vec![put_answer(204)]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        assert!(
            unfolded(&body)
                .iter()
                .any(|line| line
                    == "ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED;SCHEDULE-STATUS=2.0:mailto:bob@x"),
            "{body}"
        );
        assert!(!body.contains("DECLINED"), "{body}");
        assert_eq!(row_of(&db, id).await.etag.as_deref(), Some("\"k2\""));
    }

    #[tokio::test]
    async fn a_meeting_put_back_after_its_server_lost_it_is_scheduled_by_the_server() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = edited_meeting(&db).await;
        let gone = DavResponse {
            status: 404,
            ..Default::default()
        };
        let t = MockTransport::new(vec![put_answer(412), gone]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert_eq!(row_of(&db, id).await.caldav_href, None);
        // Once we're creating, another missing copy can't resolve a conflict.
        let t = MockTransport::new(vec![put_answer(409), put_answer(404)]);
        let synced = push_with_defaults(&db, &bus, &t, 1, "me@test.dev", &[])
            .await
            .unwrap();
        assert!(!synced.changed);
        assert!(synced.calendar_error.unwrap().contains("HTTP 404"));
        let t = MockTransport::new(vec![put_answer(201)]);
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        assert_eq!(
            t.headers_seen.lock().unwrap()[0]
                .get("If-None-Match")
                .map(String::as_str),
            Some("*")
        );
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        assert!(body.contains("SUMMARY:Review moved"), "{body}");
        assert!(!body.contains("SCHEDULE-AGENT"), "{body}");
    }

    #[tokio::test]
    async fn an_invitation_on_the_server_still_leaves_its_scheduling_to_this_app() {
        let (db, _dir) = seed_db().await;
        // An invitation from mail, kept in calendar 10 and since put there.
        let id = db
            .write(|c| {
                let ev = parse_ics(SERVER_COPY).remove(0);
                c.execute(
                    "INSERT INTO calendar_events
                        (account_id, message_id, calendar_id, ical_uid, method, summary,
                         organizer, attendees_json, starts_at, ends_at, rsvp_status, sequence,
                         ical_raw, caldav_href, etag, dirty)
                     VALUES (1, 7, 10, 'kept@server', 'REQUEST', ?1, 'alice@x', ?2, ?3, ?4,
                         'TENTATIVE', 2, ?5, '/cal/me/work/kept.ics', '\"i0\"', 1)",
                    rusqlite::params![
                        ev.summary,
                        serde_json::to_string(&serde_json::json!([
                            {"email": "bob@x", "name": "Doe, Bob", "partstat": "ACCEPTED"},
                            {"email": "me@test.dev", "partstat": "TENTATIVE"},
                        ]))?,
                        ev.starts_at_ms,
                        ev.ends_at_ms,
                        SERVER_COPY,
                    ],
                )?;
                Ok(c.last_insert_rowid())
            })
            .await
            .unwrap();
        let row = row_of(&db, id).await;
        assert!(row.caldav_href.is_some());
        let body = build_put_body(&row, Some("me@test.dev"));
        let lines = unfolded(&body);
        for line in [
            "ORGANIZER;CN=Alice;SCHEDULE-AGENT=CLIENT:mailto:alice@x",
            "ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=TENTATIVE:mailto:me@test.dev",
        ] {
            assert!(
                lines.iter().any(|written| written == line),
                "{line} in {body}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_delete_survives_a_successful_edit_and_a_failed_pull() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let deleted = seed_synced_event(&db).await;
        db.write(move |c| repo::calendar::mark_deleted(c, deleted))
            .await
            .unwrap();
        let edited = edited_meeting(&db).await;
        let mut routes = db
            .read(|c| crate::caldav::route::pending(c, 1, &[], &Default::default()))
            .await
            .unwrap();
        let pushes = routes.pushes.get_mut(&1).unwrap();
        pushes.sort_by_key(|push| !push.row.deleted);
        let t = MockTransport::new(vec![
            put_answer(403),
            put_answer(204),
            put_answer(503),
            put_answer(503),
        ]);
        let synced = crate::caldav::sync::sync_connection(
            &db,
            &bus,
            &t,
            1,
            1,
            "me@example.com",
            pushes,
            None,
        )
        .await
        .unwrap();
        assert_eq!(methods(&t), ["DELETE", "PUT", "PROPFIND", "REPORT"]);
        assert!(synced.changed);
        assert_eq!(
            synced.calendar_error.as_deref(),
            Some("Could not delete an event (HTTP 403)")
        );
        assert_eq!(row_of(&db, edited).await.etag.as_deref(), Some("\"k2\""));
        let pending = db.read(|c| repo::calendar::dirty_rows(c, 1)).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event.id, deleted);
    }

    #[tokio::test]
    async fn a_deletion_the_server_refuses_for_a_newer_version_is_told_of() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let mut told = bus.subscribe();
        let id = seed_synced_event(&db).await;
        db.write(move |c| repo::calendar::mark_deleted(c, id))
            .await
            .unwrap();
        let title = row_of(&db, id).await.event.summary;
        let t = MockTransport::new(vec![put_answer(412)]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(!row_of(&db, id).await.deleted);
        assert!(matches!(
            told.try_recv(),
            Ok(CoreEvent::CalendarConflict { event_id, summary, kept: false })
                if event_id == id && summary == title
        ));
        assert!(told.try_recv().is_err());
    }

    #[tokio::test]
    async fn tombstone_delete_sends_if_match() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = seed_synced_event(&db).await;
        db.write(move |c| repo::calendar::mark_deleted(c, id))
            .await
            .unwrap();

        let ok = DavResponse {
            dav: None,
            status: 204,
            etag: None,
            body: String::new(),
        };
        let t = MockTransport::new(vec![ok]);
        push_dirty(&db, &bus, &t, 1, "me@example.com")
            .await
            .unwrap();
        {
            let seen = t.seen.lock().unwrap();
            assert_eq!(seen[0].0, "DELETE");
            let headers = t.headers_seen.lock().unwrap();
            assert!(
                !headers[0].contains_key("Schedule-Reply"),
                "deleting an event that still takes place is the server's to tell"
            );
        }
        assert!(
            db.read(move |c| repo::calendar::sync_row_for(c, id))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_invitation_copy_leaves_the_answers_to_this_app() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        // An invitation known from mail, accepted, going to calendar 10.
        db.write(|c| {
            c.execute(
                "INSERT INTO calendar_events
                    (account_id, message_id, calendar_id, ical_uid, method, summary, organizer,
                     attendees_json, starts_at, ends_at, rsvp_status, dirty)
                 VALUES (1, 7, 10, 'inv-2@remote', 'REQUEST', 'Invite', 'alice@x',
                     '[{\"email\":\"me@test.dev\",\"partstat\":\"NEEDS-ACTION\"}]',
                     1000, 2000, 'ACCEPTED', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let created = DavResponse {
            status: 201,
            etag: Some("\"n1\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![created]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        let seen = t.seen.lock().unwrap();
        assert_eq!(seen[0].0, "PUT");
        let body = seen[0].2.as_ref().unwrap();
        assert!(
            body.contains("ORGANIZER;SCHEDULE-AGENT=CLIENT:mailto:alice@x"),
            "{body}"
        );
        assert!(
            body.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn removing_a_cancelled_invitation_tells_the_organizer_nothing() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = seed_synced_event(&db).await;
        db.write(move |c| {
            c.execute(
                "UPDATE calendar_events SET ical_raw = ?2 WHERE id = ?1",
                rusqlite::params![
                    id,
                    "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:p1@server\r\nSTATUS:CANCELLED\r\nDTSTART:20260801T090000Z\r\nORGANIZER:mailto:alice@x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
                ],
            )?;
            repo::calendar::mark_deleted(c, id)
        })
        .await
        .unwrap();
        let ok = DavResponse {
            status: 204,
            ..Default::default()
        };
        let t = MockTransport::new(vec![ok]);
        push_dirty(&db, &bus, &t, 1, "me@example.com")
            .await
            .unwrap();
        let headers = t.headers_seen.lock().unwrap();
        assert_eq!(t.seen.lock().unwrap()[0].0, "DELETE");
        assert_eq!(
            headers[0].get("Schedule-Reply").map(String::as_str),
            Some("F")
        );
    }

    #[tokio::test]
    async fn an_answer_to_one_occurrence_goes_on_its_own_vevent() {
        let (db, _dir) = seed_db().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:inv-4@remote\r\nDTSTART:20261116T090000Z\r\nDTEND:20261116T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\nSUMMARY:Weekly\r\nORGANIZER;CN=Alice:mailto:alice@x\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = db
            .write(move |c| {
                let ev = crate::calendar::parse_ics(raw).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/inv4.ics",
                    "\"e1\"",
                    raw,
                    &ev,
                )?;
                c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'inv-4@remote'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        let (row, calendar) = db
            .read(move |c| {
                Ok((
                    repo::calendar::sync_row_for(c, id)?.unwrap(),
                    repo::caldav::get_calendar(c, 10)?.unwrap(),
                ))
            })
            .await
            .unwrap();
        let written = DavResponse {
            status: 204,
            etag: Some("\"e2\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![written]);
        let second = crate::calendar::parse_dt("20261123T090000Z").unwrap().0;
        put_partstat(
            &db,
            &t,
            &row,
            &calendar,
            "me@test.dev",
            "DECLINED",
            Some(second),
        )
        .await
        .unwrap();

        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        let events = crate::calendar::parse_ics(&body);
        assert_eq!(events.len(), 2, "{body}");
        let answer = |event: &crate::calendar::IcsEvent| event.attendees[0].partstat.clone();
        assert_eq!(
            answer(&events[0]).as_deref(),
            Some("ACCEPTED"),
            "the series"
        );
        assert_eq!(events[1].recurrence_id_ms, Some(second));
        assert_eq!(answer(&events[1]).as_deref(), Some("DECLINED"));
    }

    #[tokio::test]
    async fn an_answer_on_the_server_changes_only_the_attendees_participation() {
        let (db, _dir) = seed_db().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:inv-3@remote\r\nDTSTART;TZID=Europe/Madrid:20261120T100000\r\nSUMMARY:Review\r\nORGANIZER;CN=Alice:mailto:alice@x\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@test.dev\r\nX-SERVER-PROP:kept\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = db
            .write(move |c| {
                let ev = crate::calendar::parse_ics(raw).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/inv3.ics",
                    "\"e1\"",
                    raw,
                    &ev,
                )?;
                c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'inv-3@remote'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        let (row, calendar) = db
            .read(move |c| {
                Ok((
                    repo::calendar::sync_row_for(c, id)?.unwrap(),
                    repo::caldav::get_calendar(c, 10)?.unwrap(),
                ))
            })
            .await
            .unwrap();
        let written = DavResponse {
            status: 204,
            etag: Some("\"e2\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![written]);
        put_partstat(&db, &t, &row, &calendar, "ME@test.dev", "DECLINED", None)
            .await
            .unwrap();

        let (method, url, body) = t.seen.lock().unwrap()[0].clone();
        assert_eq!(method, "PUT");
        assert_eq!(url, "https://dav.example.com/cal/me/work/inv3.ics");
        let body = body.unwrap();
        assert!(
            body.contains("ATTENDEE;RSVP=TRUE;PARTSTAT=DECLINED:mailto:me@test.dev"),
            "{body}"
        );
        for kept in [
            "X-SERVER-PROP:kept",
            "DTSTART;TZID=Europe/Madrid:20261120T100000",
            "ORGANIZER;CN=Alice:mailto:alice@x",
        ] {
            assert!(body.contains(kept), "{kept} in {body}");
        }
        assert_eq!(
            t.headers_seen.lock().unwrap()[0]
                .get("If-Match")
                .map(String::as_str),
            Some("\"e1\"")
        );
        let stored = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.etag.as_deref(), Some("\"e2\""));
        assert_eq!(stored.ical_raw.as_deref(), Some(body.as_str()));
        assert!(
            put_partstat(
                &db,
                &t,
                &row,
                &calendar,
                "someone@else.dev",
                "ACCEPTED",
                None
            )
            .await
            .is_err(),
            "an address the copy doesn't list"
        );
    }

    #[tokio::test]
    async fn rsvp_partstat_lands_in_put_body() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let id = db
            .write(|c| {
                let ev = crate::calendar::IcsEvent {
                    uid: "inv-1@remote".into(),
                    summary: Some("Invite".into()),
                    organizer: Some("alice@x".into()),
                    attendees: vec![crate::calendar::IcsAttendee {
                        email: "me@test.dev".into(),
                        name: None,
                        partstat: Some("NEEDS-ACTION".into()),
                        ..Default::default()
                    }],
                    starts_at_ms: 1_000,
                    ends_at_ms: Some(2_000),
                    ..Default::default()
                };
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/inv1.ics",
                    "\"i0\"",
                    "RAW",
                    &ev,
                )?;
                let id: i64 = c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'inv-1@remote'",
                    [],
                    |r| r.get(0),
                )?;
                repo::calendar::set_rsvp(c, id, "ACCEPTED")?;
                repo::calendar::mark_dirty(c, id)?;
                Ok(id)
            })
            .await
            .unwrap();
        let _ = id;

        let ok = DavResponse {
            dav: None,
            status: 204,
            etag: Some("\"i1\"".into()),
            body: String::new(),
        };
        let t = MockTransport::new(vec![ok]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        let seen = t.seen.lock().unwrap();
        let body = seen[0].2.as_ref().unwrap();
        assert!(
            body.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn an_answer_keeps_the_links_and_dates_the_server_wrote() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:links@server\r\n\
            DTSTART:20261102T090000Z\r\nRRULE:FREQ=WEEKLY\r\n\
            EXDATE:20261109T090000Z,20261116T090000Z,20261123T090000Z,\r\n 20261130T090000Z\r\n\
            URL:https://example.com/launch\r\n\
            CONFERENCE;VALUE=URI;FEATURE=VIDEO;LABEL=Join:https://video.example/\r\n room-1\r\n\
            X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@test.dev\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        db.write(move |c| {
            let ev = crate::calendar::parse_ics(raw).remove(0);
            repo::calendar::upsert_remote(c, 1, 10, "/cal/me/work/links.ics", "\"l0\"", raw, &ev)?;
            let id: i64 = c.query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'links@server'",
                [],
                |r| r.get(0),
            )?;
            repo::calendar::set_rsvp(c, id, "ACCEPTED")?;
            repo::calendar::mark_dirty(c, id)
        })
        .await
        .unwrap();
        let ok = DavResponse {
            status: 204,
            etag: Some("\"l1\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new(vec![ok]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        let seen = t.seen.lock().unwrap();
        let body = seen[0].2.as_ref().unwrap();
        let lines = unfolded(body);
        for line in [
            "URL:https://example.com/launch",
            "EXDATE:20261109T090000Z,20261116T090000Z,20261123T090000Z,20261130T090000Z",
            "CONFERENCE;VALUE=URI;FEATURE=VIDEO;LABEL=Join:https://video.example/room-1",
            "X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev",
        ] {
            assert_eq!(
                lines.iter().filter(|l| *l == line).count(),
                1,
                "{line:?} in {body}"
            );
        }
        assert_eq!(body.matches("URL:").count(), 1, "{body}");
    }

    /// The content lines of a calendar, unfolded (RFC 5545 §3.1).
    fn unfolded(body: &str) -> Vec<String> {
        body.replace("\r\n ", "")
            .replace("\r\n\t", "")
            .split("\r\n")
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test]
    async fn an_event_made_here_has_its_meeting_link_as_its_web_page() {
        let (db, _dir) = seed_db().await;
        let row = db
            .write(|c| {
                let id = repo::calendar::insert_local(
                    c,
                    1,
                    Some(10),
                    "local-1@flectar-mail",
                    "Planning",
                    None,
                    None,
                    Some("https://meet.google.com/aaa-bbbb-ccc"),
                    None,
                    "me@test.dev",
                    &[],
                    1_000,
                    2_000,
                    false,
                )?;
                repo::calendar::sync_row_for(c, id)
            })
            .await
            .unwrap()
            .unwrap();
        let body = build_put_body(&row, None);
        assert!(
            body.contains("\r\nURL:https://meet.google.com/aaa-bbbb-ccc\r\n"),
            "{body}"
        );
        assert!(!body.contains("CONFERENCE"), "{body}");
    }

    /// What is sent for the server's copy of the event `uid`, which has a
    /// web page and a video call, once its meeting link is `join_url`.
    async fn sent_with_link(db: &Db, uid: &'static str, join_url: &'static str) -> String {
        let raw = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTART:20261102T090000Z\r\nURL:https://example.com/agenda\r\n\
             X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let row = db
            .write(move |c| {
                let ev = crate::calendar::parse_ics(&raw).remove(0);
                let href = format!("/cal/me/work/{uid}.ics");
                repo::calendar::upsert_remote(c, 1, 10, &href, "\"c0\"", &raw, &ev)?;
                let id: i64 = c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = ?1",
                    [uid],
                    |r| r.get(0),
                )?;
                let mut args = edit(id);
                args.join_url = Some(join_url.into());
                repo::calendar::update_local_fields(c, &args, &[])?;
                repo::calendar::sync_row_for(c, id)
            })
            .await
            .unwrap()
            .unwrap();
        build_put_body(&row, None)
    }

    #[tokio::test]
    async fn a_meeting_link_changed_here_replaces_the_ones_the_server_wrote() {
        let (db, _dir) = seed_db().await;
        let kept = sent_with_link(&db, "kept@server", "https://meet.google.com/aaa-bbbb-ccc").await;
        assert!(
            kept.contains("\r\nX-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n"),
            "{kept}"
        );
        assert!(!kept.contains("CONFERENCE;"), "{kept}");

        let changed = sent_with_link(&db, "changed@server", "https://acme.zoom.us/j/1").await;
        assert!(!changed.contains("meet.google.com"), "{changed}");
        assert!(
            changed.contains("\r\nCONFERENCE;VALUE=URI;FEATURE=VIDEO:https://acme.zoom.us/j/1\r\n"),
            "{changed}"
        );
        let read_back = crate::calendar::parse_ics(&changed).remove(0);
        assert_eq!(
            read_back.join_url.as_deref(),
            Some("https://acme.zoom.us/j/1")
        );

        for body in [&kept, &changed] {
            assert_eq!(
                body.matches("\r\nURL:https://example.com/agenda\r\n")
                    .count(),
                1,
                "{body}"
            );
        }
    }

    /// The server's copy kept in calendar 10, as a pull stores it, and the
    /// calendar.
    async fn kept_copy(db: &Db) -> (i64, Calendar) {
        db.write(|c| {
            let ev = parse_ics(SERVER_COPY).remove(0);
            repo::calendar::upsert_remote(
                c,
                1,
                10,
                "/cal/me/work/kept.ics",
                "\"k1\"",
                SERVER_COPY,
                &ev,
            )?;
            let id: i64 = c.query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'kept@server'",
                [],
                |r| r.get(0),
            )?;
            Ok((id, repo::caldav::get_calendar(c, 10)?.unwrap()))
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn chosen_reminders_go_up_with_only_the_alarms_changed() {
        let (db, _dir) = seed_db().await;
        let (id, calendar) = kept_copy(&db).await;
        // An edit still waits to go up, and goes over the new version.
        db.write(move |c| repo::calendar::mark_dirty(c, id))
            .await
            .unwrap();
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        let t = MockTransport::new(vec![DavResponse {
            status: 204,
            etag: Some("\"k2\"".into()),
            ..Default::default()
        }]);
        put_reminders(&db, &t, &row, &calendar, &[60])
            .await
            .unwrap();

        let (method, url, body) = t.seen.lock().unwrap()[0].clone();
        let body = body.unwrap();
        assert_eq!(method, "PUT");
        assert!(url.ends_with("/cal/me/work/kept.ics"), "{url}");
        assert_eq!(
            t.headers_seen.lock().unwrap()[0]
                .get("If-Match")
                .map(String::as_str),
            Some("\"k1\"")
        );
        let new = new_lines(&body);
        assert_eq!(new.len(), 3, "{new:?}");
        assert!(new[0].starts_with("UID:") && new[0].ends_with("@flectar-mail"));
        assert_eq!(new[1..], ["DESCRIPTION:Reminder", "TRIGGER:-PT1H"]);
        let gone: Vec<String> = unfolded(SERVER_COPY)
            .into_iter()
            .filter(|line| !unfolded(&body).contains(line))
            .collect();
        assert_eq!(gone, ["DESCRIPTION:Soon", "TRIGGER:-PT15M"]);

        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.etag.as_deref(), Some("\"k2\""));
        assert_eq!(row.ical_raw.as_deref(), Some(body.as_str()));
        assert_eq!(
            db.read(|c| repo::calendar::dirty_rows(c, 1))
                .await
                .unwrap()
                .len(),
            1,
            "the edit still waits"
        );

        // A copy that reminds so already isn't sent again.
        let t = MockTransport::new(Vec::new());
        put_reminders(&db, &t, &row, &calendar, &[60])
            .await
            .unwrap();
        assert!(t.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_occurrence_changed_here_goes_up_over_the_copy_this_device_has() {
        use crate::caldav::task::OccurrenceChange;
        let (db, _dir) = seed_db().await;
        let weekly = SERVER_COPY.replace("SEQUENCE:2\r\n", "SEQUENCE:2\r\nRRULE:FREQ=WEEKLY\r\n");
        let id = db
            .write(move |c| {
                let ev = parse_ics(&weekly).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/weekly.ics",
                    "\"w1\"",
                    &weekly,
                    &ev,
                )?;
                Ok(c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'kept@server'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        let calendar = db
            .read(|c| repo::caldav::get_calendar(c, 10))
            .await
            .unwrap()
            .unwrap();
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        // The second, at 10:00 in Madrid, moved half an hour on.
        let second = crate::calendar::parse_dt("20261109T090000Z").unwrap().0;
        let moved = QueuedOccurrence {
            event_id: id,
            occurrence: second,
            change: Some(OccurrenceChange {
                starts_at: Some(second + 1_800_000),
                ..Default::default()
            }),
            at: second - 86_400_000,
            schedule: false,
        };
        let t = MockTransport::new(vec![DavResponse {
            status: 204,
            etag: Some("\"w2\"".into()),
            ..Default::default()
        }]);
        assert!(
            put_occurrence(&db, &t, &row, &calendar, &moved)
                .await
                .unwrap()
        );
        let (method, url, body) = t.seen.lock().unwrap()[0].clone();
        let body = body.unwrap();
        assert_eq!(method, "PUT");
        assert!(url.ends_with("/cal/me/work/weekly.ics"), "{url}");
        assert_eq!(
            t.headers_seen.lock().unwrap()[0]
                .get("If-Match")
                .map(String::as_str),
            Some("\"w1\"")
        );
        let own = parse_ics(&body)
            .into_iter()
            .find(|event| event.is_occurrence(second))
            .unwrap_or_else(|| panic!("{body}"));
        assert_eq!(own.starts_at_ms, second + 1_800_000);
        // The series and what other calendars wrote stay.
        for line in ["CATEGORIES:Work", "X-MOZ-GENERATION:3", "RRULE:FREQ=WEEKLY"] {
            assert!(unfolded(&body).iter().any(|kept| kept == line), "{line}");
        }
        let kept = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.etag.as_deref(), Some("\"w2\""));
        assert_eq!(kept.ical_raw.as_deref(), Some(body.as_str()));

        // Changed on the server meanwhile: tried again once the pull brings
        // that version. Gone from it: a change is tried again after the pull
        // that keeps its date, and a deletion has nothing left to do. While
        // its calendar isn't found either, both wait.
        let deleted = QueuedOccurrence {
            change: None,
            ..moved.clone()
        };
        for (queued, answers, waits, ended) in [
            (&moved, vec![412], false, None),
            (&moved, vec![404, 403], false, None),
            (&moved, vec![404, 404], true, None),
            (&moved, vec![410, 410], true, None),
            (&deleted, vec![404, 403], false, Some(false)),
            (&deleted, vec![404, 404], true, None),
        ] {
            let t = MockTransport::new(answers.iter().copied().map(put_answer).collect());
            let outcome = put_occurrence(&db, &t, &kept, &calendar, queued).await;
            let offline = matches!(outcome, Err(CoreError::Offline));
            assert_eq!(offline, waits, "{answers:?}");
            assert_eq!(outcome.ok(), ended, "{answers:?}");
        }
        // An edit of the series still to go up makes it anew, and the change
        // waits for that.
        let mut edited = kept.clone();
        edited.server_raw = edited.ical_raw.clone();
        let t = MockTransport::new(vec![put_answer(404), put_answer(403)]);
        let outcome = put_occurrence(&db, &t, &edited, &calendar, &moved).await;
        assert!(matches!(outcome, Err(CoreError::Offline)), "{outcome:?}");
        assert_eq!(
            db.read(move |c| repo::calendar::sync_row_for(c, id))
                .await
                .unwrap()
                .unwrap()
                .etag
                .as_deref(),
            Some("\"w2\"")
        );

        // Deleted: the series leaves it out, in its start's form.
        let t = MockTransport::new(vec![DavResponse {
            status: 204,
            ..Default::default()
        }]);
        assert!(
            put_occurrence(&db, &t, &kept, &calendar, &deleted)
                .await
                .unwrap()
        );
        let body = t.seen.lock().unwrap()[0].2.clone().unwrap();
        assert!(
            unfolded(&body)
                .iter()
                .any(|line| line == "EXDATE;TZID=Europe/Madrid:20261109T100000"),
            "{body}"
        );
        assert!(!body.contains("RECURRENCE-ID"), "{body}");
    }

    /// A series moved here with a date changed that waits, over which the
    /// server's copy wins: the conflict copy of the series has that date too,
    /// so it isn't kept a second time.
    #[tokio::test]
    async fn a_date_in_a_conflict_copy_of_its_series_is_kept_once() {
        use crate::caldav::task::{OCCURRENCE_KIND, OccurrenceChange};
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let weekly = SERVER_COPY.replace("SEQUENCE:2\r\n", "SEQUENCE:2\r\nRRULE:FREQ=WEEKLY\r\n");
        // Someone renamed it there meanwhile.
        let renamed = weekly.replace("es:Revisión", "es:Revisión anual");
        let there = server_copy(renamed, "\"w2\"");
        let id = db
            .write(move |c| {
                let ev = parse_ics(&weekly).remove(0);
                let href = "/cal/me/work/weekly.ics";
                repo::calendar::upsert_remote(c, 1, 10, href, "\"w1\"", &weekly, &ev)?;
                let id: i64 = c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'kept@server'",
                    [],
                    |r| r.get(0),
                )?;
                let queued = QueuedOccurrence {
                    event_id: id,
                    occurrence: ev.starts_at_ms + 7 * 86_400_000 + 3_600_000,
                    change: Some(OccurrenceChange {
                        summary: Some("Outside".into()),
                        ..Default::default()
                    }),
                    at: 1,
                    schedule: false,
                };
                let payload = serde_json::to_value(queued)?;
                repo::actions::enqueue(c, 1, OCCURRENCE_KIND, None, None, &payload, None)?;
                let mut args = edit(id);
                args.starts_at = ev.starts_at_ms + 3_600_000;
                repo::calendar::update_local_fields(c, &args, &[])?;
                Ok(id)
            })
            .await
            .unwrap();
        let t = MockTransport::new(vec![put_answer(412), there]);
        push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(!crate::caldav::gone_dates::keep(&db, &bus, 1).await.unwrap());
        let (open, copies) = db
            .read(move |c| {
                let copies: i64 = c.query_row(
                    "SELECT COUNT(*) FROM calendar_events WHERE calendar_id IS NULL",
                    [],
                    |r| r.get(0),
                )?;
                Ok((repo::actions::open_occurrences(c, id)?.len(), copies))
            })
            .await
            .unwrap();
        assert_eq!((open, copies), (0, 1));
    }

    #[tokio::test]
    async fn an_edit_made_here_while_an_occurrence_goes_up_stays_in_the_copy() {
        use crate::caldav::task::OccurrenceChange;
        let (db, _dir) = seed_db().await;
        let weekly = SERVER_COPY.replace("SEQUENCE:2\r\n", "SEQUENCE:2\r\nRRULE:FREQ=WEEKLY\r\n");
        let id = db
            .write(move |c| {
                let ev = parse_ics(&weekly).remove(0);
                repo::calendar::upsert_remote(
                    c,
                    1,
                    10,
                    "/cal/me/work/weekly.ics",
                    "\"w1\"",
                    &weekly,
                    &ev,
                )?;
                Ok(c.query_row(
                    "SELECT id FROM calendar_events WHERE ical_uid = 'kept@server'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        let calendar = db
            .read(|c| repo::caldav::get_calendar(c, 10))
            .await
            .unwrap()
            .unwrap();
        // The copy the change goes up from.
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        let second = crate::calendar::parse_dt("20261109T090000Z").unwrap().0;
        let moved = QueuedOccurrence {
            event_id: id,
            occurrence: second,
            change: Some(OccurrenceChange {
                starts_at: Some(second + 1_800_000),
                ..Default::default()
            }),
            at: second - 86_400_000,
            schedule: false,
        };
        // Meanwhile the series is renamed here, from that copy.
        let renamed = row.ical_raw.clone().unwrap().replace(
            "SUMMARY;LANGUAGE=es:Revisión",
            "SUMMARY;LANGUAGE=es:Planning",
        );
        db.write(move |c| {
            c.execute(
                "UPDATE calendar_events SET ical_raw = ?1 WHERE id = ?2",
                rusqlite::params![renamed, id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let t = MockTransport::new(vec![DavResponse {
            status: 204,
            etag: Some("\"w2\"".into()),
            ..Default::default()
        }]);
        assert!(
            put_occurrence(&db, &t, &row, &calendar, &moved)
                .await
                .unwrap()
        );
        let sent = t.seen.lock().unwrap()[0].2.clone().unwrap();
        assert!(sent.contains("Revisión"), "{sent}");
        // The copy keeps the new name, has the moved occurrence, and is
        // based on the server's copy now.
        let kept = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.etag.as_deref(), Some("\"w2\""));
        let copy = kept.ical_raw.unwrap();
        assert!(
            copy.contains("Planning") && !copy.contains("Revisión"),
            "{copy}"
        );
        let own = parse_ics(&copy)
            .into_iter()
            .find(|event| event.is_occurrence(second))
            .unwrap_or_else(|| panic!("{copy}"));
        assert_eq!(own.starts_at_ms, second + 1_800_000);
    }

    #[tokio::test]
    async fn reminders_set_through_google_are_read_back() {
        let (db, _dir) = seed_db().await;
        let (id, calendar) = kept_copy(&db).await;
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        let google = SERVER_COPY
            .replace("TRIGGER:-PT15M", "TRIGGER:-P0DT0H30M0S")
            .replace("SUMMARY;LANGUAGE=es:Revisión", "SUMMARY:Revisión final");
        let t = MockTransport::new(vec![DavResponse {
            status: 200,
            etag: Some("\"g2\"".into()),
            body: google.clone(),
            ..Default::default()
        }]);
        reread_copy(&db, &t, &row, &calendar).await.unwrap();
        assert_eq!(t.seen.lock().unwrap()[0].0, "GET");
        let failing = MockTransport::new(vec![put_answer(503)]);
        let failed = reread_copy(&db, &failing, &row, &calendar).await;
        assert_eq!(
            failed.unwrap_err().to_string(),
            "caldav error: GET: HTTP 503"
        );
        let row = db
            .read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.etag.as_deref(), Some("\"g2\""));
        assert_eq!(row.ical_raw.as_deref(), Some(google.as_str()));
        assert_eq!(row.event.summary.as_deref(), Some("Revisión final"));
    }

    #[tokio::test]
    async fn a_new_event_goes_up_with_its_reminders() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let insert = |uid: &'static str, all_day: bool, chosen: Option<&'static str>| {
            let db = db.clone();
            async move {
                db.write(move |c| {
                    let id = repo::calendar::insert_local(
                        c,
                        1,
                        None,
                        uid,
                        "Fresh",
                        None,
                        None,
                        None,
                        None,
                        "me@test.dev",
                        &[],
                        86_400_000,
                        2 * 86_400_000,
                        all_day,
                    )?;
                    c.execute(
                        "UPDATE calendar_events SET dirty = 1, chosen_reminders = ?2 WHERE id = ?1",
                        rusqlite::params![id, chosen],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            }
        };
        insert("timed@flectar-mail", false, None).await;
        insert("all-day@flectar-mail", true, None).await;
        insert("chosen@flectar-mail", false, Some("[5]")).await;
        insert("none@flectar-mail", false, Some("[]")).await;
        let created = || DavResponse {
            status: 201,
            etag: Some("\"n\"".into()),
            ..Default::default()
        };
        let t = MockTransport::new((0..4).map(|_| created()).collect());
        push_with_defaults(&db, &bus, &t, 1, "me@test.dev", &[15, 60])
            .await
            .unwrap();

        {
            let seen = t.seen.lock().unwrap();
            let triggers = |uid: &str| {
                let body = seen
                    .iter()
                    .filter_map(|(_, _, body)| body.as_deref())
                    .find(|body| body.contains(&format!("UID:{uid}")))
                    .unwrap();
                unfolded(body)
                    .into_iter()
                    .filter(|line| line.starts_with("TRIGGER"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                triggers("timed@flectar-mail"),
                ["TRIGGER:-PT15M", "TRIGGER:-PT1H"]
            );
            assert!(triggers("all-day@flectar-mail").is_empty());
            assert_eq!(triggers("chosen@flectar-mail"), ["TRIGGER:-PT5M"]);
            assert!(triggers("none@flectar-mail").is_empty());
        }

        // What went up is the server's now: the choices no longer wait.
        let waiting: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM calendar_events WHERE chosen_reminders IS NOT NULL",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(waiting, 0);
    }

    #[tokio::test]
    async fn a_second_save_during_create_keeps_the_uploaded_alarms_on_the_next_put() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        let push = db
            .write(|c| {
                let id = repo::calendar::insert_local(
                    c,
                    1,
                    Some(10),
                    "slow@test",
                    "Fresh",
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    5_000,
                    6_000,
                    false,
                )?;
                repo::calendar::mark_dirty(c, id)?;
                repo::event_reminders::choose(c, id, &[5, 60])?;
                let push = crate::caldav::route::pending(c, 1, &[15], &Default::default())?
                    .pushes
                    .into_values()
                    .flatten()
                    .next()
                    .unwrap();
                repo::calendar::update_local_fields(c, &edit(id), &[])?;
                Ok(push)
            })
            .await
            .unwrap();
        let t = MockTransport::new(
            (0..2)
                .map(|_| DavResponse {
                    status: 201,
                    etag: Some("\"ok\"".into()),
                    ..Default::default()
                })
                .collect(),
        );
        push_row(&db, &bus, &t, 1, "me@test.dev", &push)
            .await
            .unwrap();
        let row = row_of(&db, push.row.event.id).await;
        assert!(row.chosen_reminders.is_none());
        let local = row.ical_raw.unwrap();
        assert!(local.contains("SUMMARY:Edited"));
        assert!(local.contains("TRIGGER:-PT5M") && local.contains("TRIGGER:-PT1H"));
        assert!(push_dirty(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let seen = t.seen.lock().unwrap();
        let first = seen[0].2.as_deref().unwrap();
        let next = seen[1].2.as_deref().unwrap();
        assert!(first.contains("SUMMARY:Fresh") && next.contains("SUMMARY:Edited"));
        assert_eq!(
            preserved_chunks(first, false),
            preserved_chunks(&local, false)
        );
        assert_eq!(
            preserved_chunks(next, false),
            preserved_chunks(&local, false)
        );
    }

    async fn row_of(db: &Db, id: i64) -> SyncRow {
        db.read(move |c| repo::calendar::sync_row_for(c, id))
            .await
            .unwrap()
            .unwrap()
    }

    /// What a server answers about calendar 10: whose it is, and what the
    /// user may do with it.
    fn access_answer(owner: &str, privilege: &str) -> DavResponse {
        DavResponse {
            status: 207,
            body: format!(
                r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/cal/me/work/</d:href><d:propstat><d:prop><d:owner><d:href>{owner}</d:href></d:owner><d:current-user-principal><d:href>/principals/me/</d:href></d:current-user-principal><d:current-user-privilege-set><d:privilege><d:read/></d:privilege><d:privilege><d:{privilege}/></d:privilege></d:current-user-privilege-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
            ),
            ..Default::default()
        }
    }

    /// What a server answers about an event's Schedule-Tag.
    fn schedule_tag_answer(tag: &str) -> DavResponse {
        DavResponse {
            status: 207,
            body: format!(
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/me/work/kept.ics</d:href><d:propstat><d:prop><d:getetag>"k1"</d:getetag>{tag}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
            ),
            ..Default::default()
        }
    }

    fn put_answer(status: u16) -> DavResponse {
        DavResponse {
            status,
            etag: (status < 300).then(|| "\"k2\"".into()),
            ..Default::default()
        }
    }

    fn methods(t: &MockTransport) -> Vec<String> {
        t.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(method, _, _)| method.clone())
            .collect()
    }

    const AT: i64 = 1_793_607_000_000;

    #[tokio::test]
    async fn a_dismissal_goes_to_the_users_own_calendar_over_the_version_here() {
        let (db, _dir) = seed_db().await;
        let (id, calendar) = kept_copy(&db).await;
        let dismissal = Acknowledgement {
            occurrence: None,
            at: AT,
            until: None,
        };
        let mut access = HashMap::new();
        let t = MockTransport::new(vec![
            access_answer("/principals/me/", "write"),
            put_answer(204),
        ]);
        let row = row_of(&db, id).await;
        assert!(
            acknowledge(
                &db,
                &t,
                &row,
                &calendar,
                None,
                false,
                &mut access,
                &dismissal
            )
            .await
            .unwrap()
        );
        assert_eq!(methods(&t), ["PROPFIND", "PUT"]);
        assert_eq!(
            t.headers_seen.lock().unwrap()[1]
                .get("If-Match")
                .map(String::as_str),
            Some("\"k1\"")
        );
        let body = t.seen.lock().unwrap()[1].2.clone().unwrap();
        assert_eq!(
            new_lines(&body),
            [
                format!("X-MOZ-LASTACK:{}", fmt_utc(AT)),
                format!("ACKNOWLEDGED:{}", fmt_utc(AT)),
            ]
        );
        let row = row_of(&db, id).await;
        assert_eq!(row.etag.as_deref(), Some("\"k2\""));
        assert_eq!(row.ical_raw.as_deref(), Some(body.as_str()));

        // What the user may do with the calendar is known for the rest of
        // the cycle.
        let snooze = Acknowledgement {
            occurrence: None,
            at: AT + 60_000,
            until: Some(AT + 360_000),
        };
        let t = MockTransport::new(vec![put_answer(204)]);
        assert!(
            acknowledge(&db, &t, &row, &calendar, None, false, &mut access, &snooze)
                .await
                .unwrap()
        );
        assert_eq!(methods(&t), ["PUT"]);
        // Said once, it isn't sent again.
        let row = row_of(&db, id).await;
        let t = MockTransport::new(Vec::new());
        assert!(
            !acknowledge(&db, &t, &row, &calendar, None, false, &mut access, &snooze)
                .await
                .unwrap()
        );
        assert!(methods(&t).is_empty());
    }

    #[tokio::test]
    async fn a_dismissal_stays_here_where_others_would_see_it() {
        let (db, _dir) = seed_db().await;
        let (id, calendar) = kept_copy(&db).await;
        let row = row_of(&db, id).await;
        let dismissal = Acknowledgement {
            occurrence: None,
            at: AT,
            until: None,
        };
        // Another's calendar, or the user's to read only.
        for answer in [
            access_answer("/principals/them/", "write"),
            access_answer("/principals/me/", "read-free-busy"),
        ] {
            let t = MockTransport::new(vec![answer]);
            let told = acknowledge(
                &db,
                &t,
                &row,
                &calendar,
                None,
                false,
                &mut HashMap::new(),
                &dismissal,
            )
            .await
            .unwrap();
            assert!(!told);
            assert_eq!(methods(&t), ["PROPFIND"]);
        }
        // A meeting the user organizes for others, on a server that would
        // send it to them again.
        let t = MockTransport::new(vec![
            access_answer("/principals/me/", "write"),
            schedule_tag_answer(""),
        ]);
        let told = acknowledge(
            &db,
            &t,
            &row,
            &calendar,
            None,
            true,
            &mut HashMap::new(),
            &dismissal,
        )
        .await
        .unwrap();
        assert!(!told);
        assert_eq!(methods(&t), ["PROPFIND", "PROPFIND"]);
        assert_eq!(row_of(&db, id).await.etag.as_deref(), Some("\"k1\""));
        // One that keeps a Schedule-Tag sends it to no one.
        let t = MockTransport::new(vec![
            access_answer("/principals/me/", "write"),
            schedule_tag_answer(r#"<c:schedule-tag>"s1"</c:schedule-tag>"#),
            put_answer(201),
        ]);
        let told = acknowledge(
            &db,
            &t,
            &row,
            &calendar,
            None,
            true,
            &mut HashMap::new(),
            &dismissal,
        )
        .await
        .unwrap();
        assert!(told);
        assert_eq!(methods(&t), ["PROPFIND", "PROPFIND", "PUT"]);
    }

    #[tokio::test]
    async fn what_the_server_says_to_a_dismissal_decides_what_follows() {
        let (db, _dir) = seed_db().await;
        let (id, calendar) = kept_copy(&db).await;
        let row = row_of(&db, id).await;
        let dismissal = Acknowledgement {
            occurrence: None,
            at: AT,
            until: None,
        };
        // Changed meanwhile, asked to wait, or failing: tried again later.
        for status in [412, 429, 503] {
            let t = MockTransport::new(vec![put_answer(status)]);
            let told = put_acknowledgement(&db, &t, &row, &calendar, &dismissal).await;
            // The text leaves the event's address out.
            let expected = format!("caldav error: PUT: HTTP {status}");
            assert_eq!(told.unwrap_err().to_string(), expected);
        }
        // Gone, or turned down: it stays on this device.
        for status in [403, 404, 410] {
            let t = MockTransport::new(vec![put_answer(status), put_answer(403)]);
            let told = put_acknowledgement(&db, &t, &row, &calendar, &dismissal).await;
            assert!(!told.unwrap(), "{status}");
        }
        // While its calendar isn't found either, it waits.
        let t = MockTransport::new(vec![put_answer(404), put_answer(404)]);
        let told = put_acknowledgement(&db, &t, &row, &calendar, &dismissal).await;
        assert!(matches!(told, Err(CoreError::Offline)));
        assert_eq!(row_of(&db, id).await.ical_raw, row.ical_raw);
        // Never over a version it doesn't know.
        let mut unknown = row.clone();
        unknown.etag = None;
        let t = MockTransport::new(Vec::new());
        assert!(
            put_acknowledgement(&db, &t, &unknown, &calendar, &dismissal)
                .await
                .is_err()
        );
        assert!(methods(&t).is_empty());
    }

    #[tokio::test]
    async fn organizing_for_others_goes_by_the_addresses_the_server_schedules_for() {
        let (db, _dir) = seed_db().await;
        let (id, _) = kept_copy(&db).await;
        let event = row_of(&db, id).await.event;
        assert_eq!(event.organizer.as_deref(), Some("alice@x"));
        let schedules = |addresses: &[&str]| Scheduling {
            auto_schedule: true,
            addresses: addresses
                .iter()
                .map(|address| (*address).to_owned())
                .collect(),
        };
        // The organizer, by the account's address or one the server
        // schedules for, while the server schedules or wasn't asked.
        assert!(organizes_for_others(&event, "Alice@X", None));
        assert!(organizes_for_others(
            &event,
            "me@test.dev",
            Some(&schedules(&["alice@x"]))
        ));
        assert!(!organizes_for_others(
            &event,
            "alice@x",
            Some(&Scheduling::default())
        ));
        // An attendee.
        assert!(!organizes_for_others(&event, "me@test.dev", None));
        // For no one else.
        let mut alone = event.clone();
        alone
            .attendees
            .retain(|attendee| attendee.email == "alice@x");
        assert!(!organizes_for_others(&alone, "alice@x", None));
    }
}
