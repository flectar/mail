//! Microsoft 365 calendar sync over Graph. Outlook.com and Microsoft 365
//! expose no CalDAV endpoint, so Microsoft accounts sync their calendar via
//! the Graph API instead: push local dirty rows first (create/patch/delete),
//! then an incremental calendarView delta pull per enabled calendar, sharing
//! the CalDAV task loop, tables and event bus.
//!
//! calendarView expands recurring series into occurrences server-side, so no
//! RRULE handling happens here: each occurrence is stored as its own row
//! (rrule stays NULL and the local expander skips them). The delta link is
//! kept in the calendar's `sync_token` column; a `410 Gone` restarts from a
//! fresh window.

use crate::caldav::route::PendingPush;
use crate::caldav::sync::Synced;
use crate::calendar::{IcsAttendee, IcsEvent, meeting_link_in};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::calendar::EditedFields;
use crate::error::{CoreError, Result};
use crate::events::NewEventInfo;
use crate::graph;
use crate::models::now_ms;
use crate::net::proxy::Owner;

/// Delta windows are fixed at first sync: 90 days back, ~13 months ahead.
/// Events outside the window arrive when the token eventually expires (410)
/// and the window is re-anchored to "now".
const WINDOW_PAST_MS: i64 = 90 * 86_400_000;
const WINDOW_FUTURE_MS: i64 = 400 * 86_400_000;
const MAX_GRAPH_DELTA_PAGES: usize = 1_000;
const MAX_NEW_EVENT_NOTIFICATIONS: usize = 1_000;

/// One Microsoft connection's cycle, mirroring
/// `caldav::sync::sync_connection`: its routed local changes first, so the
/// pull sees (and agrees with) their results, then every enabled calendar.
pub async fn sync_connection(
    db: &Db,
    token: &str,
    account_id: i64,
    connection_id: i64,
    pushes: &[PendingPush],
) -> Result<Synced> {
    let owner = Owner::Account(account_id);
    let pushed = push_routed(db, owner, token, pushes).await?;

    let calendars = db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection_id))
        .await?;
    let mut synced = Synced {
        changed: pushed,
        ..Synced::default()
    };
    for cal in calendars.into_iter().filter(|c| c.enabled) {
        match sync_calendar(db, token, account_id, cal.id, &cal.url).await {
            Ok((changed, fresh)) => {
                synced.changed |= changed;
                synced.add_new_events(fresh);
            }
            Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) => return Err(error),
            Err(e) => {
                tracing::warn!("graph calendar {} sync failed: {e}", cal.id);
                let name = cal.display_name.unwrap_or(cal.url);
                synced.calendar_error.get_or_insert(format!("{name}: {e}"));
            }
        }
    }
    Ok(synced)
}

/// Push the changes routed to this connection via Graph. Updates are
/// unconditional PATCHes (Graph offers no If-Match on delegated events) of
/// the fields edited here, so a field changed in Outlook meanwhile keeps
/// Outlook's change unless it was edited here too; the next pull reconciles
/// the row.
async fn push_routed(db: &Db, owner: Owner, token: &str, pushes: &[PendingPush]) -> Result<bool> {
    let mut any = false;
    for push in pushes {
        match push_row(db, owner, token, push).await {
            Ok(()) => any = true,
            Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) => return Err(error),
            Err(e) => tracing::warn!("graph push of event {} failed: {e}", push.row.event.id),
        }
    }
    Ok(any)
}

async fn push_row(db: &Db, owner: Owner, token: &str, push: &PendingPush) -> Result<()> {
    let row = &push.row;
    let event_id = row.event.id;
    if row.deleted {
        if let Some(href) = &row.caldav_href {
            graph::delete_calendar_event(owner, token, href).await?;
        }
        db.write(move |conn| repo::calendar::hard_delete(conn, event_id))
            .await?;
        return Ok(());
    }

    let calendar_id = push.calendar.id;
    let id = match &row.caldav_href {
        Some(href) => {
            // Only what was edited here, so Outlook keeps the rest as it has
            // it, such as the body's formatting, the time zone or the room.
            if !row.edited.is_empty() {
                let ev = graph_event(&row.event, row.edited);
                graph::update_calendar_event(owner, token, href, &ev).await?;
            }
            href.clone()
        }
        None => {
            let mut ev = graph_event(&row.event, EditedFields::ALL);
            // A new event leaves out what it doesn't have.
            ev.location = ev.location.filter(Option::is_some);
            ev.body = ev.body.filter(|body| !body.is_empty());
            // Outlook keeps one reminder.
            ev.reminder = Some(push.reminders.first().copied());
            let id =
                graph::create_calendar_event(owner, token, Some(&push.calendar.url), &ev).await?;
            if id.is_empty() {
                return Err(CoreError::Other("graph create returned no event id".into()));
            }
            id
        }
    };
    let sequence = row.sequence;
    let carried = push.carried_choice().map(<[i64]>::to_vec);
    db.write(move |conn| {
        repo::calendar::clear_dirty_set_etag(conn, event_id, sequence, calendar_id, &id, None, "")?;
        if let Some(chosen) = &carried {
            repo::event_reminders::chosen_reached_server(conn, event_id, chosen, true)?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// The `fields` of `ev` as Outlook takes them. A field emptied here empties
/// Outlook's.
fn graph_event(ev: &crate::models::CalendarEvent, fields: EditedFields) -> graph::GraphEvent<'_> {
    graph::GraphEvent {
        subject: fields
            .any(EditedFields::SUMMARY)
            .then(|| ev.summary.as_deref().unwrap_or_default()),
        body: fields
            .any(EditedFields::DESCRIPTION | EditedFields::JOIN_URL)
            .then(|| event_body(ev.description.as_deref(), ev.join_url.as_deref())),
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
    }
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

async fn sync_calendar(
    db: &Db,
    token: &str,
    account_id: i64,
    calendar_id: i64,
    graph_cal_id: &str,
) -> Result<(bool, Vec<NewEventInfo>)> {
    let (_, stored_token) = db
        .read(move |conn| repo::caldav::sync_state(conn, calendar_id))
        .await?;

    // Only an incremental pull yields genuinely-new events worth announcing;
    // the initial (or re-anchored) full pull inserts the whole window.
    let mut incremental = stored_token.is_some();
    let now = now_ms();
    let fresh_url = || graph::delta_url(graph_cal_id, now - WINDOW_PAST_MS, now + WINDOW_FUTURE_MS);
    let mut url = match stored_token {
        Some(link) => link,
        None => fresh_url()?,
    };

    let mut restarted = false;
    let mut changed_any = false;
    let mut new_events: Vec<NewEventInfo> = Vec::new();
    let delta_link: Option<String>;
    let mut seen_links = std::collections::HashSet::new();
    let mut pages = 0usize;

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
        let Some(page) = graph::delta_page(Owner::Account(account_id), token, &url).await? else {
            // 410 Gone: the delta token expired, re-anchor the window once.
            if restarted {
                return Err(CoreError::CalDav("graph delta restarted twice".into()));
            }
            restarted = true;
            incremental = false;
            url = fresh_url()?;
            continue;
        };

        let (removed, upserts): (Vec<_>, Vec<_>) = page.events.into_iter().partition(|e| e.removed);

        if !upserts.is_empty() {
            changed_any = true;
            let batch_new = db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let mut fresh: Vec<NewEventInfo> = Vec::new();
                    for ev in &upserts {
                        if ev.start_ms == 0 || ev.event_type.as_deref() == Some("seriesMaster") {
                            continue;
                        }
                        let ics = ics_event(ev);
                        let inserted = repo::calendar::upsert_remote(
                            &tx,
                            account_id,
                            calendar_id,
                            &ev.id,
                            ev.etag.as_deref().unwrap_or(""),
                            "",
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
                            repo::calendar::set_series_master(
                                &tx,
                                calendar_id,
                                &ev.id,
                                master,
                                &series,
                            )?;
                        }
                    }
                    tx.commit()?;
                    Ok(fresh)
                })
                .await?;
            let remaining = MAX_NEW_EVENT_NOTIFICATIONS.saturating_sub(new_events.len());
            new_events.extend(batch_new.into_iter().take(remaining));
        }

        if !removed.is_empty() {
            changed_any = true;
            db.write(move |conn| {
                let tx = conn.transaction()?;
                for ev in &removed {
                    repo::calendar::delete_by_href(&tx, calendar_id, &ev.id)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        }

        match page.next_link {
            Some(next) => url = next,
            None => {
                delta_link = page.delta_link;
                break;
            }
        }
    }

    if !incremental {
        new_events.clear();
    }

    let synced_at = now_ms();
    db.write(move |conn| {
        repo::caldav::set_sync_state(conn, calendar_id, None, delta_link.as_deref(), synced_at)
    })
    .await?;
    Ok((changed_any, new_events))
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
fn series_uid(ical_uid: &str) -> String {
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

fn hex(bytes: &[u8]) -> String {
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
    let join_url = ev
        .join_url
        .clone()
        .or_else(|| meeting_link_in(ev.location.as_deref(), body));
    IcsEvent {
        uid,
        method: None,
        summary: ev.subject.clone(),
        location: ev.location.clone(),
        organizer: ev.organizer_email.clone(),
        organizer_name: None,
        dtstamp_ms: None,
        description: body.and_then(|body| description_from_body(body, join_url.as_deref())),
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
        recurrence_id_ms: None,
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
        reminder_minutes: ev.reminder_minutes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            all_day: false,
            cancelled: false,
            reminder_minutes: None,
        }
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
            calendar_id: Some(1),
            rrule: None,
            starts_at: 1_000,
            ends_at: Some(2_000),
            all_day: false,
            status: None,
            method: None,
            invited: false,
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
