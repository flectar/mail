use crate::caldav::gone_dates::{DeletedSeries, keep_deleted};
use crate::calendar::IcsEvent;
use crate::calendar::lone_occurrence::Named;
use crate::calendar::stored_times::{StoredCopy, StoredTimes};
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::models::{CalendarConnectionKind, CalendarEvent, EventAttendee, UpdateEventArgs};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashSet;

use super::parse_json_column;

pub(crate) mod lone_occurrences;

macro_rules! event_select {
    ($($tail:expr),+ $(,)?) => {
        concat!(
            "SELECT id, account_id, message_id, summary, location, organizer, ",
            "description, attendees_json, join_url, url, rsvp_status, is_local, ",
            "calendar_id, rrule, starts_at, ends_at, all_day, status, method ",
            "FROM calendar_events ",
            $($tail),+
        )
    };
}

macro_rules! sync_event_select {
    ($($tail:expr),+ $(,)?) => {
        concat!(
            "SELECT id, account_id, message_id, summary, location, organizer, ",
            "description, attendees_json, join_url, url, rsvp_status, is_local, ",
            "calendar_id, rrule, starts_at, ends_at, all_day, status, method, ",
            "ical_uid, sequence, caldav_href, etag, ical_raw, deleted, chosen_reminders, ",
            "edited_fields, server_raw, reminder_minutes, server_schedules, ",
            "(SELECT url FROM calendars WHERE calendars.id = calendar_events.calendar_id) ",
            "AS calendar_url, ",
            "EXISTS (SELECT 1 FROM calendars c ",
            "JOIN calendar_connections k ON k.id = c.connection_id ",
            "WHERE c.id = calendar_events.calendar_id AND k.kind = 'microsoft') AS on_outlook ",
            "FROM calendar_events ",
            $($tail),+
        )
    };
}

/// The condition for an event to show beside what an Outlook calendar has.
/// A series known from mail that Outlook holds (see [`set_series_master`])
/// shows from there alone, as long as the account has an Outlook calendar.
/// Once Outlook drops the series, nothing of it shows. A date the user keeps
/// on this device always does.
macro_rules! shows_beside_outlook {
    () => {
        "(calendar_id IS NOT NULL OR series_master_id IS NULL
          OR (message_id IS NULL AND is_local = 1)
          OR NOT EXISTS (
              SELECT 1 FROM calendars c JOIN calendar_connections k ON k.id = c.connection_id
              WHERE c.account_id = calendar_events.account_id AND k.kind = 'microsoft'
          ))"
    };
}
pub(crate) use shows_beside_outlook;

fn from_row(row: &Row) -> rusqlite::Result<CalendarEvent> {
    let attendees_json: Option<String> = row.get("attendees_json")?;
    let attendees = match attendees_json.as_deref() {
        Some(json) => parse_json_column(json, 7)?,
        None => Vec::new(),
    };
    Ok(CalendarEvent {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        message_id: row.get("message_id")?,
        summary: row.get("summary")?,
        location: row.get("location")?,
        organizer: row.get("organizer")?,
        description: row.get("description")?,
        attendees,
        join_url: row.get("join_url")?,
        url: row.get("url")?,
        rsvp_status: row.get("rsvp_status")?,
        is_local: row.get::<_, i64>("is_local")? != 0,
        editable: false,
        deletable: false,
        calendar_id: row.get("calendar_id")?,
        rrule: row.get("rrule")?,
        starts_at: row.get("starts_at")?,
        ends_at: row.get("ends_at")?,
        all_day: row.get::<_, i64>("all_day")? != 0,
        status: row.get("status")?,
        method: row.get("method")?,
        invited: false,
        answerable: false,
        removable: false,
        private: false,
        owner: None,
        recurrence_id: None,
    })
}

/// Everything the CalDAV push path needs about one dirty/tombstoned row.
#[derive(Debug, Clone)]
pub struct SyncRow {
    pub event: CalendarEvent,
    pub ical_uid: String,
    pub sequence: i64,
    pub caldav_href: Option<String>,
    pub etag: Option<String>,
    pub ical_raw: Option<String>,
    /// The server's copy while an edit of the series, written into
    /// `ical_raw` already, waits to go up (see [`set_series_copy`]).
    pub server_raw: Option<String>,
    pub deleted: bool,
    /// The reminders chosen for it here that its calendar's server doesn't
    /// have yet (see [`super::event_reminders::choose`]).
    pub chosen_reminders: Option<Vec<i64>>,
    /// The fields edited here that its calendar's server doesn't have yet.
    pub edited: EditedFields,
    /// Its JMAP server is to tell the meeting's people of the change waiting
    /// to go up, as decided when it was made (see [`note_server_schedules`]).
    pub server_schedules: bool,
    /// Its calendar is on Google, whose copies keep a formatted description
    /// as HTML in DESCRIPTION (see [`crate::calendar::description_text`]).
    pub on_google: bool,
    /// Its calendar is on Outlook, which keeps each occurrence of a series as
    /// an event of its own.
    pub on_outlook: bool,
}

fn sync_row(row: &Row) -> rusqlite::Result<SyncRow> {
    Ok(SyncRow {
        event: from_row(row)?,
        ical_uid: row.get("ical_uid")?,
        sequence: row.get("sequence")?,
        caldav_href: row.get("caldav_href")?,
        etag: row.get("etag")?,
        ical_raw: row.get("ical_raw")?,
        server_raw: row.get("server_raw")?,
        deleted: row.get::<_, i64>("deleted")? != 0,
        chosen_reminders: super::event_reminders::minutes_column(row.get("chosen_reminders")?),
        edited: EditedFields::from_bits(row.get("edited_fields")?),
        server_schedules: row.get::<_, i64>("server_schedules")? != 0,
        on_google: on_google(row.get("calendar_url")?),
        on_outlook: row.get("on_outlook")?,
    })
}

/// Fields of an event edited here, as the `edited_fields` column keeps them
/// until its calendar's server has them. An update to Outlook sends only
/// those, so what Outlook keeps of the others, like the body's formatting,
/// the time zone or the room, stays as it is. A CalDAV server gets the
/// whole event instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EditedFields(i64);

impl EditedFields {
    pub const SUMMARY: Self = Self(1);
    pub const DESCRIPTION: Self = Self(1 << 1);
    pub const LOCATION: Self = Self(1 << 2);
    /// The start, the end and whether it lasts all day.
    pub const TIMES: Self = Self(1 << 3);
    pub const ATTENDEES: Self = Self(1 << 4);
    pub const JOIN_URL: Self = Self(1 << 5);
    pub const CATEGORIES: Self = Self(1 << 6);
    pub const RECURRENCE: Self = Self(1 << 7);
    pub const ALL: Self = Self((1 << 8) - 1);

    pub fn from_bits(bits: i64) -> Self {
        Self(bits & Self::ALL.0)
    }

    pub fn bits(self) -> i64 {
        self.0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether any of `fields` is among these.
    pub fn any(self, fields: Self) -> bool {
        self.0 & fields.0 != 0
    }

    /// A description or category change does not ask guests to reconfirm the
    /// meeting. Only scheduling changes advance its iTIP SEQUENCE.
    pub fn reschedules(self) -> bool {
        self.any(
            Self::SUMMARY
                | Self::LOCATION
                | Self::TIMES
                | Self::ATTENDEES
                | Self::JOIN_URL
                | Self::RECURRENCE,
        )
    }

    /// What an edit of `event` to `args` and `attendees` changes. Text left
    /// empty is the same as none, and attendees are the same people
    /// whatever their order or the case of their addresses.
    pub fn between(
        event: &CalendarEvent,
        args: &UpdateEventArgs,
        attendees: &[EventAttendee],
    ) -> Self {
        fn text(value: Option<&str>) -> Option<&str> {
            value.filter(|value| !value.is_empty())
        }
        fn people<'a>(list: impl Iterator<Item = &'a str>) -> std::collections::BTreeSet<String> {
            list.map(str::to_lowercase).collect()
        }
        let mut edited = Self::default();
        let mut note = |field: Self, changed: bool| {
            if changed {
                edited = edited | field;
            }
        };
        note(
            Self::SUMMARY,
            text(event.summary.as_deref()) != text(Some(&args.summary)),
        );
        note(
            Self::DESCRIPTION,
            text(event.description.as_deref()) != text(args.description.as_deref()),
        );
        note(
            Self::LOCATION,
            text(event.location.as_deref()) != text(args.location.as_deref()),
        );
        note(
            Self::JOIN_URL,
            text(event.join_url.as_deref()) != text(args.join_url.as_deref()),
        );
        note(
            Self::TIMES,
            event.starts_at != args.starts_at
                || event.ends_at != args.ends_at
                || event.all_day != args.all_day,
        );
        note(
            Self::ATTENDEES,
            people(event.attendees.iter().map(|a| a.email.as_str()))
                != people(attendees.iter().map(|a| a.email.as_str())),
        );
        edited
    }
}

impl std::ops::BitOr for EditedFields {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

fn attendees_json(ev: &IcsEvent) -> Result<Option<String>> {
    if ev.attendees.is_empty() {
        return Ok(None);
    }
    let list: Vec<EventAttendee> = ev.attendees.iter().map(EventAttendee::from).collect();
    Ok(Some(serde_json::to_string(&list)?))
}

fn attendees_to_json(list: &[EventAttendee]) -> Result<Option<String>> {
    if list.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(list)?))
}

/// The guests of `ev`, the server's copy of the event `event_id`, as the
/// event keeps them: one whose answer there is the one heard here keeps when
/// they wrote it, so an older answer read later still can't undo it (see
/// [`apply_reply`]).
fn attendees_over(conn: &Connection, event_id: i64, ev: &IcsEvent) -> Result<Option<String>> {
    let had: Vec<EventAttendee> = conn
        .query_row(
            "SELECT attendees_json FROM calendar_events WHERE id = ?1",
            params![event_id],
            |row| row.get::<_, Option<String>>(0),
        )?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let list: Vec<EventAttendee> = ev
        .attendees
        .iter()
        .map(|attendee| {
            let mut guest = EventAttendee::from(attendee);
            guest.answered_at = had
                .iter()
                .find(|old| {
                    old.email.eq_ignore_ascii_case(&guest.email)
                        && old
                            .partstat
                            .as_deref()
                            .zip(guest.partstat.as_deref())
                            .is_some_and(|(old, new)| old.eq_ignore_ascii_case(new))
                })
                .and_then(|old| old.answered_at);
            guest
        })
        .collect();
    attendees_to_json(&list)
}

/// That a row isn't a copy in a calendar someone else shares with the
/// account (see [`crate::models::Calendar::owner`]). What the account's mail
/// says of a meeting is about the user's own part in it, and theirs is
/// their server's to keep.
macro_rules! not_someone_elses {
    () => {
        "NOT EXISTS (
           SELECT 1 FROM calendars c
           JOIN calendar_connections k ON k.id = c.connection_id
           WHERE c.id = calendar_events.calendar_id AND k.owner_name IS NOT NULL)"
    };
}

/// Whether one of the account's own calendars has the event `uid`.
pub(super) fn in_own_calendar(conn: &Connection, account_id: i64, uid: &str) -> Result<bool> {
    Ok(conn.query_row(
        concat!(
            "SELECT EXISTS (
               SELECT 1 FROM calendar_events
               WHERE account_id = ?1 AND ical_uid = ?2 AND calendar_id IS NOT NULL AND ",
            not_someone_elses!(),
            ")"
        ),
        params![account_id, uid],
        |row| row.get(0),
    )?)
}

const PREFERRED_MAIL_ROW_SQL: &str = concat!(
    "SELECT id FROM calendar_events
     WHERE account_id = ?1 AND ical_uid = ?2 AND ",
    not_someone_elses!(),
    " ORDER BY (message_id IS NOT NULL) DESC,
               (calendar_id IS NULL) DESC, id
     LIMIT 1"
);

/// Pick the one row an email invitation is allowed to update. Prefer the row
/// already linked to mail, then a detached row, then a stable provider copy.
/// A UID may exist in multiple provider calendars, so callers must never
/// update every matching row. Never one in someone else's calendar.
fn preferred_mail_row(conn: &Connection, account_id: i64, uid: &str) -> Result<Option<i64>> {
    conn.query_row(PREFERRED_MAIL_ROW_SQL, params![account_id, uid], |row| {
        row.get(0)
    })
    .optional()
    .map_err(Into::into)
}

/// Apply the iTIP message a mail carries (its text/calendar part) to the
/// account's calendar, by the rules of RFC 5546:
///
/// - A REQUEST, a PUBLISH or a calendar without METHOD describes the event.
///   It replaces the stored details when it is newer (SEQUENCE, then
///   DTSTAMP), and never revives a CANCELLED event without a strictly newer
///   SEQUENCE. One describing only some occurrences (RECURRENCE-ID) changes
///   just those.
/// - A CANCEL from the event's organizer cancels it, or only the occurrences
///   it names. One for an event not seen yet is kept as a cancelled
///   tombstone, because archive backfill and body re-decode parse messages
///   out of send order and the REQUEST may only arrive later.
/// - A REPLY is an attendee's answer to an event the user organizes. It
///   updates that attendee's status, and never creates or changes the event.
/// - COUNTER, REFRESH and DECLINECOUNTER are the organizer's to act on.
/// - An invitation the user sent, such as its copy in Sent, changes nothing:
///   their event is the one they created.
///
/// Our own RSVP state, the is_local flag, and CalDAV sync bookkeeping survive
/// updates. `own` holds the account's addresses, and `new` says whether an
/// event the calendar doesn't have yet joins it: updates and cancellations
/// of events it has always apply.
pub fn apply_invitation(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    calendar: &str,
    own: &OwnAddresses,
    new: NewEvents,
    originator: Originator<'_>,
) -> Result<()> {
    let events = crate::calendar::parse_ics(calendar);
    let mut uids: Vec<&str> = Vec::new();
    for event in &events {
        if !uids.contains(&event.uid.as_str()) {
            uids.push(&event.uid);
        }
    }
    for uid in uids {
        let versions: Vec<&IcsEvent> = events.iter().filter(|event| event.uid == uid).collect();
        let listed = versions.iter().any(|event| {
            event
                .attendees
                .iter()
                .any(|attendee| own.contains(&attendee.email))
        });
        // Scheduling, not just shared: an invitation, or its cancellation.
        let invites = matches!(
            versions[0].method.as_deref(),
            Some("REQUEST" | "ADD" | "CANCEL")
        );
        let invitation = Invitation {
            account_id,
            message_id,
            calendar,
            uid,
            originator,
            versions: &versions,
            adds_new: match new {
                NewEvents::Add => true,
                NewEvents::Invited => listed && invites,
                NewEvents::Hold => false,
            },
        };
        match versions[0].method.as_deref() {
            Some("REPLY") => {
                for reply in &versions {
                    apply_reply(conn, account_id, reply, own, originator)?;
                }
            }
            Some("COUNTER" | "REFRESH" | "DECLINECOUNTER") => {}
            Some("CANCEL") => apply_cancel(conn, &invitation, own)?,
            _ => {
                apply_request(conn, &invitation, own)?;
                join_held_series(conn, account_id, uid)?;
            }
        }
    }
    Ok(())
}

/// Who sent the mail an iTIP message came in. Only an event's organizer may
/// change it (RFC 5546 section 6.1.1), and only an attendee may answer for
/// themselves, so anyone else who knows an event's UID, a guest or someone
/// it was forwarded to, can't move, cancel or redirect it.
#[derive(Debug, Clone, Copy)]
pub struct Originator<'a> {
    /// The mail's From address.
    pub email: &'a str,
    /// The receiving server confirmed that From, or the user chose to trust
    /// it after the card said it couldn't be confirmed (RFC 6047 section 3).
    /// A From alone is easy to forge, and answering a message doesn't
    /// confirm who sent it.
    pub trusted: bool,
}

/// Whether the iTIP message `calendar`, from `from`, would change the event
/// the calendar has were its sender confirmed, as it doesn't until then
/// (RFC 6047 section 3): `from` organizes the event and the user doesn't,
/// and the message is newer than the calendar's version of the event, or of
/// the occurrences it is about. It follows what [`apply_invitation`]
/// changes, so a message applied waits no longer.
pub fn awaits_trust(
    conn: &Connection,
    account_id: i64,
    calendar: &str,
    from: &str,
    own: &OwnAddresses,
) -> Result<bool> {
    let events = crate::calendar::parse_ics(calendar);
    let Some(uid) = events.first().map(|event| event.uid.as_str()) else {
        return Ok(false);
    };
    let versions: Vec<&IcsEvent> = events.iter().filter(|event| event.uid == uid).collect();
    let cancel = match versions[0].method.as_deref() {
        Some("CANCEL") => true,
        Some("REPLY" | "COUNTER" | "REFRESH" | "DECLINECOUNTER") => return Ok(false),
        _ => false,
    };
    let organized_here = versions.iter().any(|event| {
        event
            .organizer
            .as_deref()
            .is_some_and(|organizer| own.contains(organizer))
    });
    let Some(id) = preferred_mail_row(conn, account_id, uid)? else {
        return Ok(false);
    };
    let organizer = Originator {
        email: from,
        trusted: true,
    };
    if (organized_here && !cancel) || !may_change(conn, id, organizer, own)? {
        return Ok(false);
    }
    let stored = conn.query_row(
        "SELECT sequence, dtstamp, COALESCE(status, '') = 'CANCELLED', dirty,
                calendar_id IS NOT NULL, deleted, rrule, starts_at, ical_raw
         FROM calendar_events WHERE id = ?1",
        params![id],
        |row| {
            Ok(StoredVersion {
                sequence: row.get(0)?,
                dtstamp: row.get(1)?,
                cancelled: row.get(2)?,
                dirty: row.get::<_, i64>(3)? != 0,
                provider: row.get(4)?,
                deleted: row.get::<_, i64>(5)? != 0,
                rrule: row.get(6)?,
                starts_at: row.get(7)?,
                ical_raw: row.get(8)?,
            })
        },
    )?;
    if stored.deleted {
        return Ok(false);
    }
    let kept = stored
        .ical_raw
        .as_deref()
        .map(crate::calendar::parse_ics)
        .unwrap_or_default();
    // An occurrence changes when the calendar hasn't got a version of it,
    // or has an older one, or one still on when the message cancels it.
    let changes_occurrence = |version: &IcsEvent| {
        let Some(original) = version.recurrence_id_ms else {
            return false;
        };
        match kept
            .iter()
            .find(|event| event.uid == uid && event.is_occurrence(original))
        {
            None => true,
            Some(had) if cancel => {
                had.status.as_deref() != Some("CANCELLED")
                    && replaces(version, had.sequence, had.dtstamp_ms)
            }
            Some(had) => is_newer(version, had.sequence, had.dtstamp_ms),
        }
    };
    if let Some(whole) = versions
        .iter()
        .find(|event| event.recurrence_id_ms.is_none())
    {
        if cancel {
            return Ok(!stored.cancelled && replaces(whole, stored.sequence, stored.dtstamp));
        }
        if stored.dirty {
            return Ok(false);
        }
        let reapplied = whole.sequence == stored.sequence;
        if is_newer(whole, stored.sequence, stored.dtstamp) {
            // Only a higher SEQUENCE brings a cancelled event back.
            return Ok(!(stored.cancelled && reapplied));
        }
        // The same version again brings its occurrences to a mail
        // invitation's copy.
        return Ok(reapplied
            && !stored.cancelled
            && !stored.provider
            && replaces(whole, stored.sequence, stored.dtstamp)
            && versions.iter().any(|version| changes_occurrence(version)));
    }
    if stored.provider || stored.dirty {
        return Ok(false);
    }
    if stored.rrule.is_none() {
        // An event that doesn't repeat is its own only occurrence, or stands
        // in for the one occurrence it was invited to.
        let stand_in = kept.iter().find_map(|event| event.recurrence_id_ms);
        let Some(version) = versions.iter().find(|event| {
            event.recurrence_id_ms.is_some_and(|original| {
                [Some(stored.starts_at), stand_in]
                    .into_iter()
                    .flatten()
                    .any(|start| (original - start).abs() < 60_000)
            })
        }) else {
            return Ok(false);
        };
        return Ok(if cancel {
            !stored.cancelled
        } else {
            stand_in.is_some() && changes_occurrence(version)
        });
    }
    Ok(versions.iter().any(|version| changes_occurrence(version)))
}

/// What [`awaits_trust`] compares a message with.
struct StoredVersion {
    sequence: i64,
    dtstamp: Option<i64>,
    cancelled: bool,
    dirty: bool,
    provider: bool,
    deleted: bool,
    rrule: Option<String>,
    starts_at: i64,
    ical_raw: Option<String>,
}

/// `event` takes the place of a version with `sequence` and `dtstamp` when
/// applied: a higher SEQUENCE, or the same one written no earlier.
fn replaces(event: &IcsEvent, sequence: i64, dtstamp: Option<i64>) -> bool {
    event.sequence > sequence
        || (event.sequence == sequence
            && match (event.dtstamp_ms, dtstamp) {
                (Some(new), Some(old)) => new >= old,
                _ => true,
            })
}

/// `event` is a later version than one with `sequence` and `dtstamp`: a
/// higher SEQUENCE, or the same one written later (RFC 5546 section 2.1.5).
fn is_newer(event: &IcsEvent, sequence: i64, dtstamp: Option<i64>) -> bool {
    event.sequence > sequence
        || (event.sequence == sequence
            && matches!((event.dtstamp_ms, dtstamp), (Some(new), Some(old)) if new > old))
}

/// Whether mail from `originator` may change the stored event `id`: its
/// organizer may, with a trusted From. An event the user organizes changes
/// only here.
fn may_change(
    conn: &Connection,
    id: i64,
    originator: Originator<'_>,
    own: &OwnAddresses,
) -> Result<bool> {
    let (organizer, is_local): (Option<String>, bool) = conn.query_row(
        "SELECT organizer, is_local FROM calendar_events WHERE id = ?1",
        params![id],
        |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
    )?;
    Ok(originator.trusted
        && !is_local
        && organizer.as_deref().is_some_and(|organizer| {
            !own.contains(organizer) && organizer.eq_ignore_ascii_case(originator.email)
        }))
}

/// Make the events `uids` that the user just added from the message
/// `message_id` their own, as events made here are, in the account's default
/// calendar. Those to go up to its server are returned.
///
/// They have no organizer, unlike one made here, as the user didn't make
/// them. A message about occurrences alone stays as it is, as it has no
/// whole event for a server to keep. One that is on this device alone
/// already isn't added a second time.
pub fn keep_added(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    uids: &[String],
) -> Result<Vec<i64>> {
    let calendar = super::caldav::default_calendar(conn, account_id)?;
    let microsoft = calendar
        .as_ref()
        .is_some_and(|calendar| calendar.kind == CalendarConnectionKind::Microsoft);
    let mut added = Vec::new();
    // The events of one file all have it as their copy.
    let mut file = String::new();
    let mut copies = std::collections::HashMap::new();
    for uid in uids {
        let Some(mut row) = preferred_mail_row(conn, account_id, uid)?
            .map(|id| sync_row_for(conn, id))
            .transpose()?
            .flatten()
        else {
            continue;
        };
        let event = &row.event;
        if row.deleted
            || event.is_local
            || event.message_id != Some(message_id)
            || event.calendar_id.is_some()
            || event.rsvp_status.is_some()
            || event.status.as_deref() == Some("CANCELLED")
        {
            continue;
        }
        if on_device(conn, uid)?.is_some() {
            hard_delete(conn, event.id)?;
            continue;
        }
        let raw = row.ical_raw.take().unwrap_or_default();
        if raw != file {
            copies = crate::calendar::own_copies(&raw);
            file = raw;
        }
        let Some(copy) = copies
            .remove(uid)
            .filter(|copy| crate::calendar::edit::has_series(copy, uid))
        else {
            continue;
        };
        row.ical_raw = Some(copy);
        let goes_up = !microsoft || crate::graphcal::takes(&row);
        conn.execute(
            "UPDATE calendar_events SET organizer = NULL, attendees_json = NULL,
                ical_raw = ?2, calendar_id = ?3, is_local = 1
             WHERE id = ?1",
            params![
                row.event.id,
                row.ical_raw,
                calendar
                    .as_ref()
                    .filter(|_| goes_up)
                    .map(|calendar| calendar.id),
            ],
        )?;
        if goes_up {
            added.push(row.event.id);
        }
    }
    Ok(added)
}

/// Bring back the event `event_id`, added from a message, that the user
/// removed here while its server still has it, with the status it has there.
/// What its deletion kept of the server's copy goes, as no edit of it waits
/// (see [`mark_deleted`]).
pub fn restore_added(conn: &Connection, event_id: i64) -> Result<()> {
    let status = sync_row_for(conn, event_id)?.and_then(|row| {
        crate::calendar::parse_ics(row.ical_raw.as_deref()?)
            .into_iter()
            .find(|event| event.uid == row.ical_uid && event.recurrence_id_ms.is_none())?
            .status
    });
    conn.execute(
        "UPDATE calendar_events
         SET deleted = 0, status = ?2, server_raw = iif(dirty = 0, NULL, server_raw)
         WHERE id = ?1",
        params![event_id, status],
    )?;
    Ok(())
}

/// Whether `event` was added from a message (see [`keep_added`]). It keeps
/// its organizer's SEQUENCE through edits made here, which that person never
/// hears of, so that their next message isn't taken for an old one.
pub fn keeps_sequence(event: &CalendarEvent) -> bool {
    event.message_id.is_some()
        && event.attendees.is_empty()
        && event.organizer.as_deref().is_none_or(str::is_empty)
}

/// Whether an event the calendar doesn't have yet joins it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewEvents {
    /// It joins: the user answered the invitation or asked to add the event.
    Add,
    /// It joins when it invites the user: a REQUEST (or ADD) with them among
    /// its guests. An event only shared (PUBLISH), or an invitation
    /// forwarded to them, waits until they add or answer it.
    Invited,
    /// It waits until the user answers or adds it.
    Hold,
}

/// One event of an iTIP message, with every version of it the message
/// carries: the whole event, or some of its occurrences.
struct Invitation<'a> {
    account_id: i64,
    message_id: i64,
    calendar: &'a str,
    uid: &'a str,
    originator: Originator<'a>,
    versions: &'a [&'a IcsEvent],
    /// It may join the calendar if the calendar doesn't have it.
    adds_new: bool,
}

impl Invitation<'_> {
    fn whole(&self) -> Option<&IcsEvent> {
        self.versions
            .iter()
            .find(|event| event.recurrence_id_ms.is_none())
            .copied()
    }
}

fn apply_request(conn: &Connection, invitation: &Invitation, own: &OwnAddresses) -> Result<()> {
    let organized_here = invitation.versions.iter().any(|event| {
        event
            .organizer
            .as_deref()
            .is_some_and(|organizer| own.contains(organizer))
    });
    if organized_here {
        return Ok(());
    }
    let raw = crate::calendar::stored_form(invitation.calendar);
    let existing = preferred_mail_row(conn, invitation.account_id, invitation.uid)?;
    if let Some(id) = existing
        && !may_change(conn, id, invitation.originator, own)?
    {
        return Ok(());
    }
    let Some(ev) = invitation.whole() else {
        // The calendar may have them already, without the series.
        if lone_occurrences::link(conn, invitation, own)? && existing.is_none() {
            return Ok(());
        }
        return apply_occurrences(conn, invitation, &raw, existing, false);
    };
    let attendee_json = attendees_json(ev)?;
    if let Some(id) = existing {
        // A provider's copy keeps its server's iCalendar text.
        conn.execute(
            "UPDATE calendar_events SET
                message_id = ?2, method = ?3, summary = ?4, location = ?5,
                organizer = COALESCE(organizer, ?6), description = ?7, attendees_json = ?8,
                join_url = ?9, sequence = ?10, rrule = ?11, tzid = ?12,
                starts_at = ?13, ends_at = ?14, all_day = ?15, status = ?16,
                dtstamp = ?17, url = ?19,
                ical_raw = CASE WHEN calendar_id IS NULL THEN ?18 ELSE ical_raw END
             WHERE id = ?1 AND dirty = 0
               AND (?10 > sequence
                    OR (?10 = sequence AND COALESCE(status, '') != 'CANCELLED'
                        AND (?17 IS NULL OR dtstamp IS NULL OR ?17 >= dtstamp)))",
            params![
                id,
                invitation.message_id,
                ev.method,
                ev.summary,
                ev.location,
                ev.organizer,
                ev.description,
                attendee_json,
                ev.join_url,
                ev.sequence,
                ev.rrule,
                ev.tzid,
                ev.starts_at_ms,
                ev.ends_at_ms,
                ev.all_day as i64,
                ev.status,
                ev.dtstamp_ms,
                raw,
                ev.url,
            ],
        )?;
    } else if invitation.adds_new {
        insert_invitation(conn, invitation, ev, ev.sequence, ev.dtstamp_ms, &raw)?;
    }
    Ok(())
}

/// Store a mail invitation the calendar doesn't have yet.
fn insert_invitation(
    conn: &Connection,
    invitation: &Invitation,
    ev: &IcsEvent,
    sequence: i64,
    dtstamp: Option<i64>,
    raw: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO calendar_events
            (account_id, message_id, ical_uid, method, summary, location, organizer,
             description, attendees_json, join_url, sequence, rrule, tzid,
             starts_at, ends_at, all_day, status, dtstamp, ical_raw, url)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
        params![
            invitation.account_id,
            invitation.message_id,
            invitation.uid,
            ev.method,
            ev.summary,
            ev.location,
            ev.organizer,
            ev.description,
            attendees_json(ev)?,
            ev.join_url,
            sequence,
            ev.rrule,
            ev.tzid,
            ev.starts_at_ms,
            ev.ends_at_ms,
            ev.all_day as i64,
            ev.status,
            dtstamp,
            raw,
            ev.url,
        ],
    )?;
    Ok(())
}

fn apply_cancel(conn: &Connection, invitation: &Invitation, own: &OwnAddresses) -> Result<()> {
    let existing = preferred_mail_row(conn, invitation.account_id, invitation.uid)?;
    // Only the event's organizer cancels it, whatever ORGANIZER the CANCEL
    // names.
    if let Some(id) = existing
        && !may_change(conn, id, invitation.originator, own)?
    {
        return Ok(());
    }
    let Some(ev) = invitation.whole() else {
        let raw = crate::calendar::stored_form(invitation.calendar);
        return apply_occurrences(conn, invitation, &raw, existing, true);
    };
    match existing {
        // A stale cancellation must not override a newer REQUEST.
        Some(id) => {
            conn.execute(
                "UPDATE calendar_events
                 SET status = 'CANCELLED', method = 'CANCEL', sequence = ?2,
                     dtstamp = COALESCE(?3, dtstamp)
                 WHERE id = ?1
                   AND (?2 > sequence
                        OR (?2 = sequence
                            AND (?3 IS NULL OR dtstamp IS NULL OR ?3 >= dtstamp)))",
                params![id, ev.sequence, ev.dtstamp_ms],
            )?;
        }
        // A cancelled event that would have waited for an answer stays out
        // of the calendar too.
        None if ev.starts_at_ms != 0 && invitation.adds_new => {
            let mut tombstone = ev.clone();
            tombstone.method = Some("CANCEL".into());
            tombstone.status = Some("CANCELLED".into());
            insert_invitation(
                conn,
                invitation,
                &tombstone,
                ev.sequence,
                ev.dtstamp_ms,
                &crate::calendar::stored_form(invitation.calendar),
            )?;
        }
        None => {}
    }
    Ok(())
}

/// What applying occurrences needs to know of the stored event.
struct StoredInvitation {
    calendar_id: Option<i64>,
    dirty: bool,
    ical_raw: Option<String>,
    rrule: Option<String>,
    starts_at: i64,
}

/// Occurrences of an event changed or cancelled on their own (RECURRENCE-ID).
/// They are merged into the stored copy of a mail invitation, so the series
/// keeps its other occurrences. A provider's copy is left to its server.
/// Without any stored copy, an invitation to occurrences alone shows the
/// first of them as an event of its own, until one for the whole event.
fn apply_occurrences(
    conn: &Connection,
    invitation: &Invitation,
    raw: &str,
    existing: Option<i64>,
    cancel: bool,
) -> Result<()> {
    let Some(id) = existing else {
        let first = invitation
            .versions
            .iter()
            .filter(|event| event.starts_at_ms != 0)
            .min_by_key(|event| event.starts_at_ms);
        if let Some(first) = first
            && !cancel
            && invitation.adds_new
        {
            let mut single = (*first).clone();
            single.rrule = None;
            // Any version of the whole event replaces this stand-in.
            insert_invitation(conn, invitation, &single, 0, None, raw)?;
        }
        return Ok(());
    };
    let stored = conn
        .query_row(
            "SELECT calendar_id, dirty, ical_raw, rrule, starts_at
             FROM calendar_events WHERE id = ?1",
            params![id],
            |row| {
                Ok(StoredInvitation {
                    calendar_id: row.get(0)?,
                    dirty: row.get::<_, i64>(1)? != 0,
                    ical_raw: row.get(2)?,
                    rrule: row.get(3)?,
                    starts_at: row.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(StoredInvitation {
        calendar_id,
        dirty,
        ical_raw: stored,
        rrule,
        starts_at,
    }) = stored
    else {
        return Ok(());
    };
    if calendar_id.is_some() || dirty {
        return Ok(());
    }
    if rrule.is_none() {
        // An event that doesn't repeat is its own only occurrence, named by
        // its start, or by the occurrence a stand-in stands for.
        let stand_in = stored
            .as_deref()
            .map(crate::calendar::parse_ics)
            .unwrap_or_default()
            .into_iter()
            .find_map(|event| event.recurrence_id_ms);
        let names_it = |event: &&&IcsEvent| {
            event.recurrence_id_ms.is_some_and(|occurrence| {
                [Some(starts_at), stand_in]
                    .into_iter()
                    .flatten()
                    .any(|start| (occurrence - start).abs() < 60_000)
            })
        };
        let Some(version) = invitation.versions.iter().find(names_it) else {
            return Ok(());
        };
        if cancel {
            conn.execute(
                "UPDATE calendar_events SET status = 'CANCELLED', method = 'CANCEL'
                 WHERE id = ?1",
                params![id],
            )?;
        } else if stand_in.is_some()
            && let Some(merged) = crate::calendar::merge_occurrences(
                stored.as_deref().unwrap_or_default(),
                raw,
                invitation.uid,
                false,
            )
        {
            // A newer version of the one occurrence the invitation is for.
            conn.execute(
                "UPDATE calendar_events SET
                    message_id = ?2, summary = ?3, location = ?4, organizer = ?5,
                    description = ?6, attendees_json = ?7, join_url = ?8,
                    starts_at = ?9, ends_at = ?10, all_day = ?11, status = ?12,
                    ical_raw = ?13, url = ?14
                 WHERE id = ?1",
                params![
                    id,
                    invitation.message_id,
                    version.summary,
                    version.location,
                    version.organizer,
                    version.description,
                    attendees_json(version)?,
                    version.join_url,
                    version.starts_at_ms,
                    version.ends_at_ms,
                    version.all_day as i64,
                    version.status,
                    merged,
                    version.url,
                ],
            )?;
        }
        return Ok(());
    }
    let merged = crate::calendar::merge_occurrences(
        stored.as_deref().unwrap_or_default(),
        raw,
        invitation.uid,
        cancel,
    );
    if let Some(merged) = merged {
        conn.execute(
            "UPDATE calendar_events SET ical_raw = ?2, message_id = ?3 WHERE id = ?1",
            params![id, merged, invitation.message_id],
        )?;
    }
    Ok(())
}

/// An attendee's answer to an event the user organizes: their status in it
/// follows the newest answer heard from them, so an older one read later
/// can't undo it (RFC 5546 §2.1.5). Answers to an earlier version of the
/// event, or for single occurrences, change nothing. An event that outlived
/// its calendar is no account's, and hears its answers too. The answer goes up to
/// the event's copy on its calendar server too, unless the server takes it
/// in itself (see [`send_answers_up`]).
fn apply_reply(
    conn: &Connection,
    account_id: i64,
    reply: &IcsEvent,
    own: &OwnAddresses,
    originator: Originator<'_>,
) -> Result<()> {
    if reply.recurrence_id_ms.is_some() {
        return Ok(());
    }
    let mut statement = conn.prepare(concat!(
        "SELECT id, sequence, attendees_json, organizer, is_local
         FROM calendar_events
         WHERE account_id IN (?1, 0) AND ical_uid = ?2 AND deleted = 0 AND ",
        not_someone_elses!(),
    ))?;
    let rows = statement
        .query_map(params![account_id, reply.uid], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)? != 0,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for (id, sequence, attendees, organizer, is_local) in rows {
        let organizes = is_local || organizer.as_deref().is_some_and(|o| own.contains(o));
        let Some(attendees) = attendees.filter(|_| organizes && reply.sequence >= sequence) else {
            continue;
        };
        let mut attendees: Vec<EventAttendee> = serde_json::from_str(&attendees)?;
        let mut changed = false;
        for answer in &reply.attendees {
            // Only the attendee themselves answers for them.
            if !originator.trusted || !answer.email.eq_ignore_ascii_case(originator.email) {
                continue;
            }
            let Some(partstat) = answer.partstat.as_deref() else {
                continue;
            };
            let Some(entry) = attendees
                .iter_mut()
                .find(|entry| entry.email.eq_ignore_ascii_case(&answer.email))
            else {
                continue;
            };
            let newer = match (reply.dtstamp_ms, entry.answered_at) {
                (Some(new), Some(old)) => new >= old,
                (None, Some(_)) => false,
                (_, None) => true,
            };
            if newer {
                entry.partstat = Some(partstat.to_string());
                entry.answered_at = reply.dtstamp_ms.or(entry.answered_at);
                changed = true;
            }
        }
        if changed {
            conn.execute(
                "UPDATE calendar_events SET attendees_json = ?2 WHERE id = ?1",
                params![id, attendees_to_json(&attendees)?],
            )?;
            send_answers_up(conn, account_id, id, own)?;
        }
    }
    Ok(())
}

/// Have the answers to the meeting `event_id` heard here go up to its copy
/// on its CalDAV server with the next push, those its server leaves to the
/// organizer's side (see [`crate::event_edit::answers_to_send_up`]), so
/// that the user's other calendars see them and a pull doesn't take them
/// back. Until then the event waits to go up, as after an edit.
fn send_answers_up(
    conn: &Connection,
    account_id: i64,
    event_id: i64,
    own: &OwnAddresses,
) -> Result<()> {
    let Some(row) = sync_row_for(conn, event_id)? else {
        return Ok(());
    };
    let Some(calendar) = row
        .event
        .calendar_id
        .map(|id| super::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    let scheduling =
        super::caldav::scheduling(conn, calendar.connection_id)?.map(|(scheduling, _)| scheduling);
    if crate::event_edit::answers_to_send_up(&row, &calendar, scheduling.as_ref(), own).is_empty() {
        return Ok(());
    }
    // One push takes every answer heard before it.
    let waiting: bool = conn.query_row(
        "SELECT dirty FROM calendar_events WHERE id = ?1",
        params![event_id],
        |row| row.get(0),
    )?;
    if waiting {
        return Ok(());
    }
    mark_dirty(conn, event_id)?;
    super::actions::enqueue(
        conn,
        account_id,
        "cal_put",
        None,
        None,
        &serde_json::json!({ "eventId": event_id }),
        None,
    )?;
    Ok(())
}

/// The link to the message an event was made from (#260), kept by the row
/// a server's copy of the event updates, as [`upsert_remote`] finds it.
/// Outlook calendars have no field for it, so their copies come without.
pub fn message_link_of_remote(
    conn: &Connection,
    account_id: i64,
    calendar_id: i64,
    href: &str,
    uid: &str,
) -> Result<Option<String>> {
    let url: Option<Option<String>> = conn
        .query_row(
            "SELECT url FROM calendar_events
             WHERE (calendar_id = ?1 AND caldav_href = ?2)
                OR (account_id = ?3 AND ical_uid = ?4
                    AND (calendar_id = ?1 OR calendar_id IS NULL))
             ORDER BY CASE
                        WHEN calendar_id = ?1 AND caldav_href = ?2 THEN 0
                        WHEN calendar_id = ?1 THEN 1
                        WHEN message_id IS NOT NULL THEN 2
                        ELSE 3
                      END,
                      id
             LIMIT 1",
            params![calendar_id, href, account_id, uid],
            |row| row.get(0),
        )
        .optional()?;
    Ok(url
        .flatten()
        .filter(|url| crate::mid_url::message_id(url).is_some()))
}

/// Have the events `uid` that only this device has step aside for a
/// server's copy: a change that outlived its calendar (see
/// [`super::caldav::forget_calendar`]) becomes a conflict copy once another
/// calendar has the event. Until then it keeps its UID, by which its guests
/// answer. It is no account's, and an edit of it waits for no server. So the
/// first account whose server has the event makes it a copy, even if it was
/// another's.
pub(super) fn set_kept_apart(conn: &Connection, account_id: i64, uid: &str) -> Result<()> {
    let kept = conn
        .prepare_cached(
            "SELECT id FROM calendar_events
             WHERE account_id IN (?1, 0) AND ical_uid = ?2 AND calendar_id IS NULL
               AND is_local = 1 AND message_id IS NULL AND switched_to IS NULL
               AND (dirty = 0 OR account_id = 0) AND deleted = 0",
        )?
        .query_map(params![account_id, uid], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for id in kept {
        if let Some(row) = sync_row_for(conn, id)? {
            crate::caldav::push::keep_conflict_copy(conn, &row)?;
            hard_delete(conn, id)?;
        }
    }
    Ok(())
}

/// Upsert an event pulled from a CalDAV collection, keyed by (calendar_id,
/// href), then by UID within that same collection (resource renames), with an
/// unfiled UID fallback that adopts rows which arrived first as mail invites,
/// or that a switch to a JMAP server handed over (see
/// [`super::caldav::hand_over_calendar`]). Those are the user's own part in
/// a meeting, so a calendar someone else shares with them adopts none, nor
/// does the file of a calendar subscription, and both leave what only this
/// device has as it is.
/// A same-UID row in a different provider calendar is deliberately distinct.
/// Rows with local unsynced edits (dirty/deleted) are never clobbered - the
/// push path resolves them via If-Match - and neither are events that only
/// this device has (see [`set_kept_apart`]).
///
/// Returns `true` when a brand-new row was inserted (not an update of an
/// existing event), so the pull can surface genuinely-new events to the user.
#[allow(clippy::too_many_arguments)]
pub fn upsert_remote(
    conn: &Connection,
    account_id: i64,
    calendar_id: i64,
    href: &str,
    etag: &str,
    ical_raw: &str,
    ev: &IcsEvent,
) -> Result<bool> {
    let own = conn
        .prepare_cached(
            "SELECT k.owner_name IS NULL AND k.kind <> 'subscription' FROM calendars c
             JOIN calendar_connections k ON k.id = c.connection_id
             WHERE c.id = ?1",
        )?
        .query_row(params![calendar_id], |row| row.get::<_, bool>(0))
        .optional()?
        .unwrap_or(true);
    if own {
        set_kept_apart(conn, account_id, &ev.uid)?;
    }
    let existing: Option<(i64, i64, i64, Option<i64>, bool)> = conn
        .query_row(
            "SELECT id, dirty, deleted, calendar_id,
                    caldav_href IS NULL AND chosen_reminders IS NOT NULL
             FROM calendar_events
             WHERE (calendar_id = ?1 AND caldav_href = ?2)
                OR (account_id = ?3 AND ical_uid = ?4
                    AND (calendar_id = ?1 OR (calendar_id IS NULL AND ?5)))
             ORDER BY CASE
                        WHEN calendar_id = ?1 AND caldav_href = ?2 THEN 0
                        WHEN calendar_id = ?1 THEN 1
                        WHEN message_id IS NOT NULL THEN 2
                        ELSE 3
                      END,
                      id
             LIMIT 1",
            params![calendar_id, href, account_id, ev.uid, own],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    match existing {
        Some((_, dirty, _, _, _)) if dirty != 0 => Ok(false),
        // Tombstone awaiting our own server-side DELETE - the push resolves it.
        Some((_, _, deleted, Some(_), _)) if deleted != 0 => Ok(false),
        // A deleted row with no collection is a terminal mail-invite
        // tombstone; the event demonstrably exists on the server, so the
        // server wins and the update below revives it (deleted = 0).
        Some((id, _, _, _, choice_waits)) => {
            let attendees = attendees_over(conn, id, ev)?;
            // The link to the message the event was made from (#260) stays
            // when the server's copy comes without a URL, as a calendar that
            // doesn't keep the property sends it.
            conn.execute(
                "UPDATE calendar_events SET
                    deleted = 0,
                    calendar_id = ?2, caldav_href = ?3, etag = ?4, ical_raw = ?5,
                    ical_uid = ?6, summary = ?7, location = ?8, organizer = ?9,
                    description = ?10, attendees_json = ?11, join_url = ?12,
                    sequence = ?13, rrule = ?14, tzid = ?15, starts_at = ?16,
                    ends_at = ?17, all_day = ?18, status = ?19,
                    url = CASE WHEN ?20 IS NULL AND url LIKE 'mid:%' THEN url ELSE ?20 END,
                    reminder_minutes = ?21, server_raw = NULL, switched_to = NULL
                 WHERE id = ?1",
                params![
                    id,
                    calendar_id,
                    href,
                    etag,
                    ical_raw,
                    ev.uid,
                    ev.summary,
                    ev.location,
                    ev.organizer,
                    ev.description,
                    attendees,
                    ev.join_url,
                    ev.sequence,
                    ev.rrule,
                    ev.tzid,
                    ev.starts_at_ms,
                    ev.ends_at_ms,
                    ev.all_day as i64,
                    ev.status,
                    ev.url,
                    ev.reminder_minutes,
                ],
            )?;
            // Most often an invitation stored from mail, which the server
            // has now. Reminders chosen for it here go there too, as they go
            // up with an event's first copy (see
            // `crate::caldav::route::PendingPush::carried_choice`).
            if choice_waits {
                super::event_reminders::send_choice(conn, account_id, id)?;
            }
            Ok(false)
        }
        None => {
            conn.execute(
                "INSERT INTO calendar_events
                    (account_id, calendar_id, caldav_href, etag, ical_raw, ical_uid,
                     summary, location, organizer, description, attendees_json,
                     join_url, sequence, rrule, tzid, starts_at, ends_at, all_day, status, url,
                     reminder_minutes)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
                params![
                    account_id,
                    calendar_id,
                    href,
                    etag,
                    ical_raw,
                    ev.uid,
                    ev.summary,
                    ev.location,
                    ev.organizer,
                    ev.description,
                    attendees_json(ev)?,
                    ev.join_url,
                    ev.sequence,
                    ev.rrule,
                    ev.tzid,
                    ev.starts_at_ms,
                    ev.ends_at_ms,
                    ev.all_day as i64,
                    ev.status,
                    ev.url,
                    ev.reminder_minutes,
                ],
            )?;
            Ok(true)
        }
    }
}

/// Insert an event created in Flectar Mail (we are the organizer).
#[allow(clippy::too_many_arguments)]
pub fn insert_local(
    conn: &Connection,
    account_id: i64,
    calendar_id: Option<i64>,
    uid: &str,
    summary: &str,
    location: Option<&str>,
    description: Option<&str>,
    join_url: Option<&str>,
    url: Option<&str>,
    organizer: &str,
    attendees: &[EventAttendee],
    starts_at: i64,
    ends_at: i64,
    all_day: bool,
) -> Result<i64> {
    let attendees_json = attendees_to_json(attendees)?;
    conn.execute(
        "INSERT INTO calendar_events
            (account_id, calendar_id, ical_uid, method, summary, location, organizer,
             description, attendees_json, join_url, url, is_local,
             starts_at, ends_at, all_day, status)
         VALUES (?1,?2,?3,'REQUEST',?4,?5,?6,?7,?8,?9,?10,1,?11,?12,?13,'CONFIRMED')",
        params![
            account_id,
            calendar_id,
            uid,
            summary,
            location,
            organizer,
            description,
            attendees_json,
            join_url,
            url,
            starts_at,
            ends_at,
            all_day as i64,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Apply a local edit: replace the user-editable fields, advance SEQUENCE for
/// scheduling changes, note which fields changed ([`EditedFields`]), and flag
/// the row dirty so the push picks it up. A meeting-link web page follows it.
pub fn update_local_fields(
    conn: &Connection,
    args: &UpdateEventArgs,
    attendees: &[EventAttendee],
) -> Result<()> {
    let Some(event) = get(conn, args.event_id)? else {
        return Ok(());
    };
    let edited = EditedFields::between(&event, args, attendees);
    conn.execute(
        "UPDATE calendar_events SET
            summary = ?2, description = ?3, location = ?4, join_url = ?5,
            url = CASE WHEN url = join_url THEN ?5 ELSE url END,
            starts_at = ?6, ends_at = ?7, all_day = ?8, attendees_json = ?9,
            edited_fields = edited_fields | ?10,
            sequence = sequence + ?11, dirty = 1
         WHERE id = ?1",
        params![
            args.event_id,
            args.summary,
            args.description,
            args.location,
            args.join_url,
            args.starts_at,
            args.ends_at,
            args.all_day as i64,
            attendees_to_json(attendees)?,
            edited.bits(),
            (edited.reschedules() && !keeps_sequence(&event)) as i64,
        ],
    )?;
    Ok(())
}

/// Note `fields` of the event as edited here (see [`EditedFields`]).
pub fn mark_edited(conn: &Connection, event_id: i64, fields: EditedFields) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET edited_fields = edited_fields | ?2 WHERE id = ?1",
        params![event_id, fields.bits()],
    )?;
    Ok(())
}

/// Flag our own RSVP change for the CalDAV push (PARTSTAT PUT).
pub fn mark_dirty(conn: &Connection, event_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET dirty = 1 WHERE id = ?1",
        params![event_id],
    )?;
    Ok(())
}

/// Tombstone: hidden from every listing, deleted on the server at next push.
/// In a JMAP calendar it keeps what the server has of the event now, which
/// tells whether the server changed it before the deletion gets there. The
/// copy here may differ from that, as by a date whose change the server
/// refused. An event with an edit waiting to go up has the copy that edit
/// was made over already.
pub fn mark_deleted(conn: &Connection, event_id: i64) -> Result<()> {
    super::jmap_calendars::keep_server_copy(conn, event_id)?;
    conn.execute(
        "UPDATE calendar_events SET deleted = 1, status = 'CANCELLED' WHERE id = ?1",
        params![event_id],
    )?;
    Ok(())
}

pub fn hard_delete(conn: &Connection, event_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM calendar_events WHERE id = ?1",
        params![event_id],
    )?;
    Ok(())
}

/// After its server deleted an event: the row goes, unless the event was
/// brought back here meanwhile. That one waits to go up as a new one.
pub fn deleted_on_server(conn: &Connection, event_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM calendar_events WHERE id = ?1 AND deleted = 1",
        params![event_id],
    )?;
    conn.execute(
        "UPDATE calendar_events
         SET caldav_href = NULL, etag = NULL, server_raw = NULL, dirty = 1,
             sequence = sequence + 1
         WHERE id = ?1",
        params![event_id],
    )?;
    Ok(())
}

/// Makes way for the row `event_id` to become the event `href` of its
/// server, which a pull may have brought as another row, as when the answer
/// to its creation got lost. Of the two, the one that isn't deleted stays,
/// or of two such the one with a change waiting to go up, else this one. An
/// edit of this one is then kept as a conflict copy, and reminders chosen for
/// the one that goes are the other's. Whether it is this one that stays.
pub fn take_place_of(
    conn: &Connection,
    event_id: i64,
    calendar_id: i64,
    href: &str,
) -> Result<bool> {
    let other: Option<(i64, bool, bool)> = conn
        .query_row(
            "SELECT id, dirty, deleted FROM calendar_events
             WHERE calendar_id = ?1 AND caldav_href = ?2 AND id <> ?3",
            params![calendar_id, href, event_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((other, waits, deleted)) = other else {
        return Ok(true);
    };
    let this = sync_row_for(conn, event_id)?.filter(|row| !row.deleted);
    let stays = this.is_some() && (deleted || !waits);
    let (kept, gone) = if stays {
        (event_id, other)
    } else {
        (other, event_id)
    };
    if let Some(this) = this.filter(|_| !deleted) {
        if !stays && !this.edited.is_empty() {
            crate::caldav::push::keep_conflict_copy(conn, &this)?;
        }
        let chosen = conn.execute(
            "UPDATE calendar_events SET chosen_reminders = gone.chosen_reminders
             FROM (SELECT chosen_reminders FROM calendar_events WHERE id = ?2) AS gone
             WHERE id = ?1 AND calendar_events.chosen_reminders IS NULL
               AND gone.chosen_reminders IS NOT NULL",
            params![kept, gone],
        )?;
        if chosen > 0 {
            super::event_reminders::send_choice(conn, this.event.account_id, kept)?;
        }
    }
    hard_delete(conn, gone)?;
    Ok(stays)
}

/// After a successful PUT: record the server's identity for the row. The
/// row is no longer pending when the version that went up, `sequence`, and
/// its non-scheduling fields still match. Those fields don't advance SEQUENCE.
/// An edit made meanwhile keeps its local copy and goes up over this new
/// server baseline next.
pub fn clear_dirty_set_etag(
    conn: &Connection,
    event_id: i64,
    sequence: i64,
    calendar_id: i64,
    href: &str,
    etag: Option<&str>,
    ical_raw: &str,
) -> Result<()> {
    let Some(row) = sync_row_for(conn, event_id)? else {
        return Ok(());
    };
    let current = row.sequence == sequence && pushed_copy_matches(&row, ical_raw);
    let local =
        (!current && row.caldav_href.is_none() && ical_raw.contains("BEGIN:VALARM")).then(|| {
            crate::calendar::edit::with_first_alarms(
                &crate::caldav::push::build_put_body(&row, None),
                ical_raw,
                &row.ical_uid,
            )
        });
    conn.execute(
        "UPDATE calendar_events SET
            dirty = CASE WHEN ?6 THEN 0 ELSE dirty END,
            edited_fields = CASE WHEN ?6 THEN 0 ELSE edited_fields END,
            server_schedules = CASE WHEN ?6 THEN 0 ELSE server_schedules END,
            calendar_id = ?2, caldav_href = ?3, etag = COALESCE(?4, etag),
            ical_raw = CASE WHEN ?6 THEN ?5 ELSE COALESCE(?7, ical_raw) END,
            server_raw = CASE WHEN ?6 THEN NULL ELSE ?5 END
         WHERE id = ?1",
        params![event_id, calendar_id, href, etag, ical_raw, current, local],
    )?;
    Ok(())
}

/// SEQUENCE doesn't cover metadata or independently changed occurrences.
/// Compare the public copy using the existing answer-only comparison, plus
/// editor metadata, not its fresh DTSTAMP or carried private alarms.
fn pushed_copy_matches(row: &SyncRow, pushed: &str) -> bool {
    let current = crate::caldav::push::build_put_body(row, None);
    if crate::calendar::edit::answered_meanwhile(&current, &current, pushed, &row.ical_uid)
        .is_none()
    {
        return false;
    }
    let metadata = |raw: &str| {
        let mut values = crate::calendar::parse_ics_on(raw, row.on_google)
            .into_iter()
            .filter(|event| event.uid == row.ical_uid)
            .map(|event| {
                let details = crate::calendar::editor::read_on(
                    raw,
                    &row.ical_uid,
                    event.recurrence_id_ms,
                    row.on_google,
                );
                (
                    event.recurrence_id_ms,
                    event.description.filter(|text| !text.is_empty()),
                    details.html,
                    details.categories,
                )
            })
            .collect::<Vec<_>>();
        values.sort_by_key(|value| value.0);
        values
    };
    metadata(&current) == metadata(pushed)
}

/// The server's newer copy of an event whose edit here waits to go up, when
/// the server changed it meanwhile only in its guests' answers (see
/// [`crate::calendar::edit::answered_meanwhile`]): `copy`, the event's copy
/// here with those answers, at the server's version `etag`, which reads
/// `server`. The edit stays to go up over it, and the event's guests take
/// those answers, but for the ones heard here that go up with it, `heard`
/// (each a guest's address and answer).
pub fn take_answers(
    conn: &Connection,
    event_id: i64,
    etag: &str,
    copy: &str,
    server: &str,
    heard: &[(String, String)],
) -> Result<()> {
    let Some(event) = get(conn, event_id)? else {
        return Ok(());
    };
    let answers: Vec<EventAttendee> = crate::calendar::parse_ics(server)
        .iter()
        .find(|series| series.recurrence_id_ms.is_none())
        .map(|series| series.attendees.iter().map(EventAttendee::from).collect())
        .unwrap_or_default();
    let attendees: Vec<EventAttendee> = event
        .attendees
        .into_iter()
        .map(|guest| {
            let heard_here = heard
                .iter()
                .any(|(email, _)| email.eq_ignore_ascii_case(&guest.email));
            match answers
                .iter()
                .find(|answer| answer.email.eq_ignore_ascii_case(&guest.email))
            {
                Some(answer) if !heard_here => EventAttendee {
                    partstat: answer.partstat.clone(),
                    ..guest
                },
                _ => guest,
            }
        })
        .collect();
    conn.execute(
        "UPDATE calendar_events SET etag = ?2, ical_raw = ?3, attendees_json = ?4,
            server_raw = CASE WHEN server_raw IS NULL THEN NULL ELSE ?5 END
         WHERE id = ?1",
        params![event_id, etag, copy, attendees_to_json(&attendees)?, server],
    )?;
    Ok(())
}

/// Whether the event `row` still waits to go up as it was routed, with
/// answers heard here alone: nothing of it was edited here since (see
/// [`crate::caldav::route::PendingPush::answers`]).
fn waits_with_answers_alone(conn: &Connection, row: &SyncRow) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT dirty = 1 AND deleted = 0 AND edited_fields = 0
                AND server_raw IS NULL AND sequence = ?2
             FROM calendar_events WHERE id = ?1",
            params![row.event.id, row.sequence],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// The server's newer copy of the event `row`, which went up with answers
/// heard here alone, `heard` (each a guest's address and answer), when the
/// server changed it meanwhile in more than its guests' answers: the event
/// takes that copy, `server` at its version `etag`, as a pull would. The
/// answers stay to go up over it when they answer the same version of the
/// event as before (RFC 5546 §2.1.5), and the event as it then reads is
/// returned. None when the server's copy was rescheduled meanwhile, which
/// asks its guests anew (RFC 6638 §3.2.8), and when the event was edited
/// here meanwhile, which then goes up as edits do.
#[allow(clippy::too_many_arguments)]
pub fn take_copy(
    conn: &Connection,
    account_id: i64,
    row: &SyncRow,
    calendar_id: i64,
    href: &str,
    etag: &str,
    server: &str,
    heard: &[(String, String)],
) -> Result<Option<SyncRow>> {
    if !waits_with_answers_alone(conn, row)? {
        return Ok(None);
    }
    let event_id = row.event.id;
    let events = crate::calendar::parse_ics_on(server, row.on_google);
    let series = events
        .iter()
        .find(|event| event.recurrence_id_ms.is_none())
        .or_else(|| events.first());
    conn.execute(
        "UPDATE calendar_events SET dirty = 0 WHERE id = ?1",
        params![event_id],
    )?;
    let Some(series) = series else {
        return Ok(None);
    };
    upsert_remote(conn, account_id, calendar_id, href, etag, server, series)?;
    if series.recurrence_id_ms.is_some() || series.sequence != row.sequence {
        return Ok(None);
    }
    let Some(event) = get(conn, event_id)? else {
        return Ok(None);
    };
    let attendees: Vec<EventAttendee> = event
        .attendees
        .into_iter()
        .map(|guest| {
            match heard
                .iter()
                .find(|(email, _)| email.eq_ignore_ascii_case(&guest.email))
            {
                Some((_, answer)) => EventAttendee {
                    partstat: Some(answer.clone()),
                    answered_at: row
                        .event
                        .attendees
                        .iter()
                        .find(|had| had.email.eq_ignore_ascii_case(&guest.email))
                        .and_then(|had| had.answered_at),
                    ..guest
                },
                None => guest,
            }
        })
        .collect();
    conn.execute(
        "UPDATE calendar_events SET attendees_json = ?2, dirty = 1 WHERE id = ?1",
        params![event_id, attendees_to_json(&attendees)?],
    )?;
    sync_row_for(conn, event_id)
}

/// The event `row`, which went up with answers heard here alone, when its
/// server's copy, `href` in calendar `calendar_id`, was removed meanwhile:
/// the event goes too, as a pull would take it away, unless it was edited
/// here meanwhile. Gives it as [`delete_by_href`] does.
pub fn take_removal(
    conn: &Connection,
    row: &SyncRow,
    calendar_id: i64,
    href: &str,
) -> Result<Vec<DeletedSeries>> {
    if !waits_with_answers_alone(conn, row)? {
        return Ok(Vec::new());
    }
    conn.execute(
        "UPDATE calendar_events SET dirty = 0 WHERE id = ?1",
        params![row.event.id],
    )?;
    delete_by_href(conn, calendar_id, href)
}

/// The event `row`, which went up with answers heard here alone, when its
/// server refused them: the answers stay here alone, and the event stops
/// waiting to go up, so that pulls bring the server's changes to it again,
/// unless it was edited here meanwhile.
pub fn keep_answers_here(conn: &Connection, row: &SyncRow) -> Result<()> {
    if waits_with_answers_alone(conn, row)? {
        conn.execute(
            "UPDATE calendar_events SET dirty = 0 WHERE id = ?1",
            params![row.event.id],
        )?;
    }
    Ok(())
}

/// The server's copy of an event after a change to it alone, such as its
/// alarms: the event's fields stay as they are, and so does an edit still
/// to go up, which goes over this version.
pub fn set_server_copy(
    conn: &Connection,
    event_id: i64,
    etag: Option<&str>,
    ical_raw: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET etag = COALESCE(?2, etag), ical_raw = ?3, server_raw = NULL
         WHERE id = ?1",
        params![event_id, etag, ical_raw],
    )?;
    Ok(())
}

/// The Graph id of the series an occurrence belongs to, when Outlook keeps
/// the occurrences of a series as events of their own (see
/// [`set_series_master`]).
pub fn series_master_of(conn: &Connection, event_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT series_master_id FROM calendar_events WHERE id = ?1",
            params![event_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// A partial Graph update without its series can reuse this exact
/// instance's last synced fields. Never use an unsent local change.
pub(crate) fn synced_graph_occurrence(
    conn: &Connection,
    calendar_id: i64,
    graph_id: &str,
    series_id: &str,
) -> Result<Option<(SyncRow, Option<i64>)>> {
    Ok(conn
        .prepare_cached(sync_event_select!(
            "WHERE calendar_id = ?1 AND caldav_href = ?2 AND series_master_id = ?3
               AND deleted = 0 AND dirty = 0"
        ))?
        .query_row(params![calendar_id, graph_id, series_id], |row| {
            Ok((sync_row(row)?, row.get("reminder_minutes")?))
        })
        .optional()?)
}

/// The copy and the UID of the event `graph_id` of an Outlook calendar, when
/// it was made on this device.
pub(crate) fn graph_copy_made_here(
    conn: &Connection,
    calendar_id: i64,
    graph_id: &str,
) -> Result<Option<(Option<String>, String)>> {
    Ok(conn
        .prepare_cached(
            "SELECT ical_raw, ical_uid FROM calendar_events
             WHERE calendar_id = ?1 AND caldav_href = ?2 AND is_local = 1",
        )?
        .query_row(params![calendar_id, graph_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?)
}

/// A Graph master authored on this device. UID or organizer equality is
/// deliberately insufficient: only the server ID saved after our own create,
/// in this exact calendar, proves that an occurrence may edit this master.
pub(crate) fn local_graph_master(
    conn: &Connection,
    calendar_id: i64,
    graph_id: &str,
) -> Result<Option<SyncRow>> {
    let id = conn
        .query_row(
            "SELECT e.id FROM calendar_events e
             JOIN calendars c ON c.id = e.calendar_id
             JOIN calendar_connections connection ON connection.id = c.connection_id
             WHERE e.calendar_id = ?1 AND e.caldav_href = ?2 AND e.is_local = 1
               AND e.rrule IS NOT NULL AND e.deleted = 0 AND connection.kind = 'microsoft'
             LIMIT 1",
            params![calendar_id, graph_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    id.map(|id| sync_row_for(conn, id))
        .transpose()
        .map(Option::flatten)
}

/// The real Graph instance backing one occurrence of a locally authored
/// master. The instance retains its own UID/server ID; only list entries are
/// proxies, never persisted rows.
pub(crate) fn graph_occurrence_row(
    conn: &Connection,
    master: &SyncRow,
    original: i64,
) -> Result<Option<SyncRow>> {
    let (Some(calendar), Some(href)) = (master.event.calendar_id, master.caldav_href.as_deref())
    else {
        return Ok(None);
    };
    let mut statement = conn.prepare(
        "SELECT id, ical_raw FROM calendar_events
         WHERE calendar_id = ?1 AND series_master_id = ?2 AND deleted = 0",
    )?;
    let rows = statement
        .query_map(params![calendar, href], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, raw) in rows {
        if raw.as_deref().is_some_and(|raw| {
            crate::calendar::parse_ics(raw)
                .iter()
                .any(|event| event.recurrence_id_ms == Some(original))
        }) {
            return sync_row_for(conn, id);
        }
    }
    Ok(None)
}

/// The series of [`series_with_listed_occurrences`]. It runs for every month
/// shown, from an index of the events that name their series.
const SERIES_WITH_LISTED_OCCURRENCES_SQL: &str = "
    SELECT DISTINCT master.id FROM calendar_events master
    JOIN calendar_events occurrence ON occurrence.calendar_id = master.calendar_id
      AND occurrence.series_master_id = master.caldav_href
    WHERE master.rrule IS NOT NULL AND occurrence.deleted = 0
      AND NOT (master.is_local = 1 AND (master.dirty = 1 OR master.deleted = 1))";

/// The repeating events whose occurrences a server lists by themselves, so
/// that a month shows those and not occurrences worked out from the rule.
/// Not a series made here with a change that waits to reach the server.
pub(crate) fn series_with_listed_occurrences(
    conn: &Connection,
) -> Result<std::collections::HashSet<i64>> {
    let mut statement = conn.prepare(SERIES_WITH_LISTED_OCCURRENCES_SQL)?;
    let series = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(series)
}

/// The occurrences [`graph_occurrence_proxies`] starts from. It runs for
/// every month shown, from an index of the events that name their series.
const LISTED_OCCURRENCES_OF_LOCAL_SERIES_SQL: &str = "
    SELECT occurrence.id, occurrence.ical_raw, master.id, master.rrule,
           master.dirty = 1 OR master.deleted = 1, master.account_id
    FROM calendar_events occurrence
    JOIN calendar_events master ON master.calendar_id = occurrence.calendar_id
         AND master.caldav_href = occurrence.series_master_id
         AND master.account_id = occurrence.account_id
    JOIN calendars c ON c.id = master.calendar_id
    JOIN calendar_connections connection ON connection.id = c.connection_id
     WHERE master.is_local = 1 AND occurrence.deleted = 0
       AND connection.kind = 'microsoft' AND c.enabled = 1";

/// Expose real server instances with a local master's edit target, without
/// granting edit rights to unrelated Microsoft events or expanding instances
/// a second time. Pending whole-series edits/deletions take precedence over
/// stale server instances; otherwise their times and exception fields prevail.
pub(crate) fn graph_occurrence_proxies(
    conn: &Connection,
    events: &mut Vec<CalendarEvent>,
    start_ms: i64,
    end_ms: i64,
) -> Result<()> {
    let mut proxies = std::collections::HashMap::new();
    let mut hidden = std::collections::HashSet::new();
    let mut accounts = std::collections::HashSet::new();
    let mut statement = conn.prepare(LISTED_OCCURRENCES_OF_LOCAL_SERIES_SQL)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, raw, master, rrule, pending, account) in rows {
        if pending {
            hidden.insert(id);
            continue;
        }
        let Some(rrule) = rrule else {
            continue;
        };
        if let Some(original) = raw.as_deref().and_then(|raw| {
            crate::calendar::parse_ics(raw)
                .into_iter()
                .find_map(|event| event.recurrence_id_ms)
        }) {
            proxies.insert(id, (master, rrule, original));
            accounts.insert(account);
        }
    }
    let mut waiting = Vec::new();
    for account in accounts {
        waiting.extend(
            super::actions::waiting_occurrences(conn, account)?
                .into_iter()
                .filter_map(|payload| {
                    serde_json::from_value::<crate::caldav::task::QueuedOccurrence>(payload).ok()
                }),
        );
    }
    // list_range sees the server time. Include candidates moved into an
    // otherwise empty window, then test the effective span after replay.
    for change in &waiting {
        if change
            .change
            .as_ref()
            .is_some_and(|c| c.starts_at.is_some() || c.length.is_some())
            && let Some((&id, _)) = proxies.iter().find(|(_, (master, _, original))| {
                *master == change.event_id && *original == change.occurrence
            })
            && !events.iter().any(|event| event.id == id)
            && let Some(event) = get(conn, id)?
        {
            events.push(event);
        }
    }
    events.retain_mut(|event| {
        if hidden.contains(&event.id) {
            return false;
        }
        let Some((master, rrule, original)) = proxies.get(&event.id) else {
            return true;
        };
        event.id = *master;
        event.is_local = true;
        event.rrule = Some(rrule.clone());
        event.recurrence_id = Some(*original);
        // A pending edit stays visible while Graph still has the old copy.
        for queued in waiting
            .iter()
            .filter(|queued| queued.event_id == *master && queued.occurrence == *original)
        {
            let Some(change) = &queued.change else {
                return false;
            };
            if let Some(value) = &change.summary {
                event.summary = Some(value.clone());
            }
            if let Some(value) = &change.location {
                event.location = Some(value.clone());
            }
            if let Some(value) = &change.description {
                event.description = Some(value.clone());
            }
            if let Some(value) = &change.join_url {
                event.join_url = Some(value.clone());
            }
            let length = change
                .length
                .or(event.ends_at.map(|end| end - event.starts_at));
            event.starts_at = change.starts_at.unwrap_or(event.starts_at);
            event.ends_at = length.map(|length| event.starts_at + length);
        }
        event.starts_at < end_ms && event.ends_at.unwrap_or(event.starts_at) >= start_ms
    });
    Ok(())
}

/// Rows with unsynced local changes (edits and tombstones) for one account.
/// Deleted mail-invite rows that no CalDAV collection ever adopted are
/// terminal tombstones with nothing to delete remotely - the push paths must
/// not see them, or they would purge the row and let the next archive
/// re-parse of the invitation email resurrect the event.
pub fn dirty_rows(conn: &Connection, account_id: i64) -> Result<Vec<SyncRow>> {
    let mut stmt = conn.prepare(sync_event_select!(
        "WHERE account_id = ?1 AND (dirty = 1 OR deleted = 1)
           AND NOT (deleted = 1 AND calendar_id IS NULL AND message_id IS NOT NULL)"
    ))?;
    let rows = stmt
        .query_map(params![account_id], sync_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Edits of a collection's events from its server that never reached it.
/// An invitation from mail that is only answered isn't one.
pub fn unsent_edits(conn: &Connection, calendar_id: i64) -> Result<Vec<SyncRow>> {
    let mut stmt = conn.prepare(sync_event_select!(
        "WHERE calendar_id = ?1 AND dirty = 1 AND deleted = 0 AND caldav_href IS NOT NULL
           AND (message_id IS NULL OR is_local = 1 OR edited_fields <> 0)"
    ))?;
    let rows = stmt
        .query_map(params![calendar_id], sync_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Makes the account's events that are on this device alone no account's, as
/// one made without an account is, so that they stay when the account goes.
pub fn keep_on_device(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET account_id = 0, message_id = NULL
         WHERE account_id = ?1 AND calendar_id IS NULL AND is_local = 1 AND deleted = 0",
        [account_id],
    )?;
    Ok(())
}

/// Notes whether the JMAP server of the event `event_id` is to tell the
/// meeting's people of the change to it about to wait to go up, `server`
/// (see [`crate::event_edit::server_schedules`]), until it went up (see
/// [`clear_dirty_set_etag`]). An edit goes up with the edits waiting
/// already, which keep being told of when they were to be, so that no one
/// misses them, and a `deletion` goes up alone. Whether the server is to
/// tell of what goes up.
pub fn note_server_schedules(
    conn: &Connection,
    event_id: i64,
    server: bool,
    deletion: bool,
) -> Result<bool> {
    let noted = conn
        .query_row(
            "UPDATE calendar_events
             SET server_schedules = CASE WHEN NOT ?3 AND (dirty = 1 OR deleted = 1)
                                         THEN MAX(server_schedules, ?2) ELSE ?2 END
             WHERE id = ?1
             RETURNING server_schedules",
            params![event_id, server, deletion],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    Ok(noted.unwrap_or(false))
}

pub fn sync_row_for(conn: &Connection, event_id: i64) -> Result<Option<SyncRow>> {
    let mut stmt = conn.prepare(sync_event_select!("WHERE id = ?1"))?;
    let mut rows = stmt.query_map(params![event_id], sync_row)?;
    Ok(rows.next().transpose()?)
}

/// (id, href, etag) for every synced event of one collection - the pull pass
/// diffs this against the server listing to find remote deletions/changes.
pub fn hrefs_for_calendar(
    conn: &Connection,
    calendar_id: i64,
) -> Result<Vec<(i64, String, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT id, caldav_href, etag FROM calendar_events
         WHERE calendar_id = ?1 AND caldav_href IS NOT NULL",
    )?;
    let rows = stmt
        .query_map(params![calendar_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Remove an event the server no longer has (unless locally dirty). Rows that
/// also exist as a mail invite become terminal tombstones instead: purging
/// them would let the next re-parse of the archived invitation email (fresh
/// index, body re-decode) resurrect an event that was deleted everywhere.
///
/// `id` is matched against either `caldav_href` (the normal case - the
/// server dropped exactly this resource/instance) or `series_master_id`
/// (Microsoft Graph: deleting a whole recurring series sends one `@removed`
/// item carrying the series master's id, which was never stored as its own
/// row - see `graphcal.rs` - so it must cascade to every occurrence row that
/// recorded it as their master).
///
/// Dates of a series that were changed here and never went up stay in
/// copies (see [`keep_deleted`]). Gives the series they are of.
pub fn delete_by_href(
    conn: &Connection,
    calendar_id: i64,
    href: &str,
) -> Result<Vec<DeletedSeries>> {
    let series: Vec<i64> = conn
        .prepare(
            "SELECT id FROM calendar_events
             WHERE calendar_id = ?1 AND (caldav_href = ?2 OR series_master_id = ?2)
               AND rrule IS NOT NULL AND dirty = 0 AND deleted = 0",
        )?
        .query_map(params![calendar_id, href], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let kept = keep_deleted(conn, &series)?;
    conn.execute(
        "UPDATE calendar_events
         SET deleted = 1, status = 'CANCELLED',
             calendar_id = NULL, caldav_href = NULL, etag = NULL
         WHERE calendar_id = ?1 AND (caldav_href = ?2 OR series_master_id = ?2)
           AND dirty = 0 AND deleted = 0 AND message_id IS NOT NULL",
        params![calendar_id, href],
    )?;
    conn.execute(
        "DELETE FROM calendar_events
         WHERE calendar_id = ?1 AND (caldav_href = ?2 OR series_master_id = ?2)
           AND dirty = 0 AND deleted = 0",
        params![calendar_id, href],
    )?;
    Ok(kept)
}

/// The columns that [`Place::of`] reads.
const PLACE: &str = "starts_at, ends_at, all_day, rrule,
                     CASE WHEN rrule IS NOT NULL THEN ical_raw END AS raw";

/// When an event takes place, as seen from a window.
struct Place {
    starts_at: i64,
    ends_at: i64,
    /// Whether a series has an occurrence in the window. None for a single
    /// event, and for a rule that can't be followed.
    repeats: Option<bool>,
}

impl Place {
    fn of(row: &rusqlite::Row<'_>, from: i64, until: i64) -> rusqlite::Result<Self> {
        let starts_at: i64 = row.get("starts_at")?;
        let ends_at = row.get::<_, Option<i64>>("ends_at")?.unwrap_or(starts_at);
        let all_day = row.get("all_day")?;
        let rrule: Option<String> = row.get("rrule")?;
        let raw: Option<String> = row.get("raw")?;
        let repeats = rrule
            .and_then(|rrule| {
                crate::caldav::rrule::expand(
                    &rrule,
                    starts_at,
                    ends_at - starts_at,
                    all_day,
                    raw.as_deref(),
                    from,
                    until,
                )
            })
            .map(|occurrences| !occurrences.is_empty());
        Ok(Self {
            starts_at,
            ends_at,
            repeats,
        })
    }
}

/// Takes one event off that its server no longer has. One known from mail
/// stays known as removed.
fn remove_row(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events
         SET deleted = 1, status = 'CANCELLED',
             calendar_id = NULL, caldav_href = NULL, etag = NULL
         WHERE id = ?1 AND message_id IS NOT NULL",
        [id],
    )?;
    conn.execute(
        "DELETE FROM calendar_events WHERE id = ?1 AND message_id IS NULL",
        [id],
    )?;
    Ok(())
}

/// As [`delete_by_href`], for a server that can only speak for the time from
/// `from` to `until`: what lies outside stays, each event of a series judged
/// on its own.
pub fn delete_by_href_between(
    conn: &Connection,
    calendar_id: i64,
    href: &str,
    from: i64,
    until: i64,
) -> Result<Vec<DeletedSeries>> {
    let gone: Vec<Option<i64>> = conn
        .prepare(&format!(
            "SELECT id, {PLACE} FROM calendar_events
             WHERE calendar_id = ?1 AND (caldav_href = ?2 OR series_master_id = ?2)
               AND dirty = 0 AND deleted = 0"
        ))?
        .query_map(params![calendar_id, href], |row| {
            let place = Place::of(row, from, until)?;
            let touches = place
                .repeats
                .unwrap_or(place.starts_at <= until && place.ends_at >= from);
            touches.then(|| row.get(0)).transpose()
        })?
        .collect::<rusqlite::Result<_>>()?;
    let gone: Vec<i64> = gone.into_iter().flatten().collect();
    let kept = keep_deleted(conn, &gone)?;
    for id in gone {
        remove_row(conn, id)?;
    }
    Ok(kept)
}

/// An event that its server didn't name.
pub struct Unnamed {
    id: i64,
    pub href: String,
    /// It is a series made here.
    pub repeats: bool,
}

/// The events of a calendar between `from` and `until` that aren't among
/// those its server `named`. One with a change that waits here, to it or its
/// series, isn't among them, and neither are those in `sent`.
pub fn unnamed(
    conn: &Connection,
    calendar_id: i64,
    named: &HashSet<String>,
    sent: &HashSet<i64>,
    from: i64,
    until: i64,
) -> Result<Vec<Unnamed>> {
    struct Held {
        event: Unnamed,
        series: Option<String>,
        waits: bool,
        inside: bool,
    }
    let account_id: i64 = conn.query_row(
        "SELECT account_id FROM calendars WHERE id = ?1",
        [calendar_id],
        |row| row.get(0),
    )?;
    let mut waiting = super::actions::queued_calendar_events(conn, account_id)?;
    waiting.extend(sent);
    let held: Vec<Held> = conn
        .prepare(&format!(
            "SELECT id, caldav_href, series_master_id, dirty = 1 OR deleted = 1, {PLACE}
             FROM calendar_events WHERE calendar_id = ?1 AND caldav_href IS NOT NULL"
        ))?
        .query_map([calendar_id], |row| {
            let id = row.get(0)?;
            let place = Place::of(row, from, until)?;
            Ok(Held {
                event: Unnamed {
                    id,
                    href: row.get(1)?,
                    repeats: row.get::<_, Option<String>>("rrule")?.is_some(),
                },
                series: row.get(2)?,
                waits: row.get::<_, bool>(3)? || waiting.contains(&id),
                // A series is where it takes place.
                inside: place
                    .repeats
                    .unwrap_or(place.starts_at >= from && place.ends_at <= until),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let waiting_series: HashSet<String> = held
        .iter()
        .filter(|held| held.waits)
        .map(|held| held.event.href.clone())
        .collect();
    Ok(held
        .into_iter()
        .filter(|held| {
            let series = held.series.as_ref();
            held.inside
                && !held.waits
                && !series.is_some_and(|series| waiting_series.contains(series))
                && !named.contains(&held.event.href)
        })
        .map(|held| held.event)
        .collect())
}

/// Removes the [`unnamed`] events, as [`delete_by_href`] does. Whether any went,
/// and the series of which dates stay.
pub fn remove_unnamed(
    conn: &Connection,
    calendar_id: i64,
    named: &HashSet<String>,
    sent: &HashSet<i64>,
    from: i64,
    until: i64,
) -> Result<(bool, Vec<DeletedSeries>)> {
    let gone: Vec<i64> = unnamed(conn, calendar_id, named, sent, from, until)?
        .into_iter()
        .map(|event| event.id)
        .collect();
    let kept = keep_deleted(conn, &gone)?;
    for &id in &gone {
        remove_row(conn, id)?;
    }
    Ok((!gone.is_empty(), kept))
}

/// Take a server's copy of an event off its calendar here, as
/// [`super::caldav::forget_calendar`] does with those of a calendar it
/// stops syncing: the event is still on the server, in a calendar that
/// doesn't show here.
pub fn forget_event(conn: &Connection, event_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events
         SET calendar_id = NULL, caldav_href = NULL, etag = NULL, dirty = 0, edited_fields = 0,
             server_raw = NULL, server_schedules = 0,
             is_local = CASE WHEN message_id IS NULL THEN 1 ELSE is_local END,
             account_id = CASE WHEN message_id IS NULL THEN 0 ELSE account_id END
         WHERE id = ?1 AND (message_id IS NOT NULL OR (dirty = 1 AND deleted = 0))",
        params![event_id],
    )?;
    conn.execute(
        "DELETE FROM calendar_events WHERE id = ?1 AND calendar_id IS NOT NULL",
        params![event_id],
    )?;
    Ok(())
}

/// Record which (unstored) series master an occurrence/exception row belongs
/// to, so a later series-wide deletion can find it via `delete_by_href`.
/// Record that the occurrence `href` belongs to Exchange's series
/// `series_master_id`, known by `series_uid`, the UID its invitation
/// carried. An invitation to that series known from mail, also one whose
/// message is gone, is then the series Exchange holds: it is answered there
/// and shown from there.
pub fn set_series_master(
    conn: &Connection,
    calendar_id: i64,
    href: &str,
    series_master_id: &str,
    series_uid: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET series_master_id = ?3, series_uid = ?4
         WHERE calendar_id = ?1 AND caldav_href = ?2",
        params![calendar_id, href, series_master_id, series_uid],
    )?;
    conn.execute(
        "UPDATE calendar_events SET series_master_id = ?3
         WHERE calendar_id IS NULL AND (message_id IS NOT NULL OR is_local = 0)
           AND ical_uid = ?2
           AND account_id = (SELECT account_id FROM calendars WHERE id = ?1)",
        params![calendar_id, series_uid, series_master_id],
    )?;
    Ok(())
}

/// Tie an invitation known from mail to the series Exchange already holds
/// for it, if any (see [`set_series_master`]).
fn join_held_series(conn: &Connection, account_id: i64, uid: &str) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET series_master_id = (
             SELECT held.series_master_id FROM calendar_events held
             WHERE held.account_id = ?1 AND held.series_uid = ?2
               AND held.calendar_id IS NOT NULL AND held.series_master_id IS NOT NULL
             LIMIT 1)
         WHERE account_id = ?1 AND ical_uid = ?2 AND calendar_id IS NULL
           AND message_id IS NOT NULL AND series_master_id IS NULL",
        params![account_id, uid],
    )?;
    Ok(())
}

/// For an invitation known from mail whose series Exchange holds: that
/// series' Graph id, and a calendar holding its occurrences.
pub fn held_series(conn: &Connection, event_id: i64) -> Result<Option<(String, i64)>> {
    Ok(conn
        .query_row(
            "SELECT mail.series_master_id, held.calendar_id
             FROM calendar_events mail
             JOIN calendar_events held ON held.series_master_id = mail.series_master_id
                  AND held.account_id = mail.account_id AND held.calendar_id IS NOT NULL
             WHERE mail.id = ?1 AND mail.calendar_id IS NULL
             LIMIT 1",
            params![event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// The event's copy with one of its occurrences changed or deleted (see
/// [`crate::caldav::task::QueuedOccurrence`]), before it goes to the server
/// or as it went (`etag`, its version there). The series' own fields stay as
/// they are. Its SEQUENCE stays at least the copy's; changing an occurrence
/// must not reschedule the series just because a series edit is pending.
pub fn set_occurrence_copy(
    conn: &Connection,
    event_id: i64,
    etag: Option<&str>,
    ical_raw: &str,
) -> Result<()> {
    let sequence = crate::calendar::parse_ics(ical_raw)
        .iter()
        .find(|event| event.recurrence_id_ms.is_none())
        .map_or(0, |series| series.sequence);
    conn.execute(
        "UPDATE calendar_events SET etag = COALESCE(?2, etag), ical_raw = ?3,
            sequence = MAX(sequence, ?4),
            server_raw = CASE WHEN ?2 IS NULL THEN server_raw ELSE NULL END
         WHERE id = ?1",
        params![event_id, etag, ical_raw, sequence],
    )?;
    Ok(())
}

/// The event's copy with an edit of its series written into it before the
/// edit goes up (see [`crate::caldav::push::edited_copy`]), and the rule it
/// repeats by there, whose end moves with the series. The server's copy it
/// was written over is kept until the edit is up, to tell what the server
/// changed meanwhile (see [`rebase_edit`]).
pub fn set_series_copy(
    conn: &Connection,
    event_id: i64,
    ical_raw: &str,
    rrule: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET ical_raw = ?2, rrule = COALESCE(?3, rrule),
            server_raw = CASE WHEN caldav_href IS NULL THEN NULL
                              ELSE COALESCE(server_raw, ical_raw) END
         WHERE id = ?1",
        params![event_id, ical_raw, rrule],
    )?;
    Ok(())
}

/// Keep the event's iCalendar text as it now reads, such as with the user's
/// answer in it. The event isn't sent anywhere for this.
pub fn set_ical_raw(conn: &Connection, event_id: i64, raw: &str) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET ical_raw = ?2 WHERE id = ?1",
        params![event_id, raw],
    )?;
    Ok(())
}

/// Record our RSVP (ACCEPTED | TENTATIVE | DECLINED).
pub fn set_rsvp(conn: &Connection, event_id: i64, status: &str) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events SET rsvp_status = ?2 WHERE id = ?1",
        params![event_id, status],
    )?;
    Ok(())
}

pub fn get(conn: &Connection, event_id: i64) -> Result<Option<CalendarEvent>> {
    let mut stmt = conn.prepare(event_select!("WHERE id = ?1"))?;
    let mut rows = stmt.query_map(params![event_id], from_row)?;
    Ok(rows.next().transpose()?)
}

/// Take out of the calendar the invitation a message brought, while it is
/// still unanswered and only known from mail. Returns how many rows went.
pub fn forget_unanswered_invitation(conn: &Connection, message_id: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM calendar_events
         WHERE message_id = ?1 AND calendar_id IS NULL AND is_local = 0 AND dirty = 0
           AND COALESCE(rsvp_status, 'NEEDS-ACTION') = 'NEEDS-ACTION'",
        params![message_id],
    )?)
}

/// The event's iCalendar object as last received: a calendar server's copy,
/// or the invitation that brought it by mail.
pub fn ical_raw(conn: &Connection, event_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT ical_raw FROM calendar_events WHERE id = ?1",
            params![event_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

/// The user's calendar's version of an event: the row an invitation for it
/// updates, with what tells two versions apart.
#[derive(Debug, Clone)]
pub struct CalendarVersion {
    pub event: CalendarEvent,
    pub sequence: i64,
    pub dtstamp: Option<i64>,
    pub deleted: bool,
    /// Its iCalendar text, with any occurrences changed or answered on their
    /// own.
    pub ical_raw: Option<String>,
}

/// The calendar's version of `uid` in the account, or on this device alone,
/// if it has one.
pub fn version(conn: &Connection, account_id: i64, uid: &str) -> Result<Option<CalendarVersion>> {
    let version = match preferred_mail_row(conn, account_id, uid)? {
        Some(id) => version_of_row(conn, id)?,
        None => None,
    };
    if version.as_ref().is_none_or(|version| version.deleted)
        && let Some(id) = on_device(conn, uid)?
    {
        return version_of_row(conn, id);
    }
    Ok(version)
}

/// The event `uid` that is on this device alone, such as one that outlived
/// its calendar (see [`super::caldav::forget_calendar`]). It is no account's
/// and no message's any more.
fn on_device(conn: &Connection, uid: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM calendar_events
         WHERE account_id = 0 AND ical_uid = ?1 AND calendar_id IS NULL
           AND is_local = 1 AND deleted = 0
         ORDER BY id LIMIT 1",
        [uid],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// The calendar's version of what a message is about: the event `uid`, or
/// its occurrence `occurrence`, should the calendar have that without its
/// series.
pub(crate) fn version_about(
    conn: &Connection,
    account_id: i64,
    uid: &str,
    occurrence: Option<Named>,
) -> Result<Option<CalendarVersion>> {
    if let Some(occurrence) = occurrence
        && let Some(alone) = lone_occurrences::version(conn, account_id, uid, occurrence)?
        && !alone.deleted
    {
        return Ok(Some(alone));
    }
    version(conn, account_id, uid)
}

/// The version of its event that the row `id` is.
fn version_of_row(conn: &Connection, id: i64) -> Result<Option<CalendarVersion>> {
    let Some(event) = get(conn, id)? else {
        return Ok(None);
    };
    let (sequence, dtstamp, deleted, ical_raw): (i64, Option<i64>, i64, Option<String>) = conn
        .query_row(
            "SELECT sequence, dtstamp, deleted, ical_raw FROM calendar_events WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    Ok(Some(CalendarVersion {
        event,
        sequence,
        dtstamp,
        deleted: deleted != 0,
        ical_raw,
    }))
}

/// The rows that are the meeting `uid` in the account: its own, one on this
/// device alone, and the occurrences Exchange keeps of it (see
/// [`set_series_master`]).
pub fn meeting_rows(conn: &Connection, account_id: i64, uid: &str) -> Result<Vec<i64>> {
    let mut statement = conn.prepare(
        "SELECT id FROM calendar_events
         WHERE (account_id = ?1 AND (ical_uid = ?2 OR series_uid = ?2))
            OR (account_id = 0 AND ical_uid = ?2)",
    )?;
    let rows = statement
        .query_map(params![account_id, uid], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Keep the calendar a message carries, for the card shown above it.
pub fn keep_message_calendar(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    calendar: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO message_calendars (message_id, account_id, calendar) VALUES (?1, ?2, ?3)
         ON CONFLICT(message_id) DO UPDATE SET account_id = ?2, calendar = ?3",
        params![message_id, account_id, calendar],
    )?;
    Ok(())
}

/// The calendar a message carries together with its owning account.
pub fn message_calendar_entry(conn: &Connection, message_id: i64) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT account_id, calendar FROM message_calendars WHERE message_id = ?1",
            params![message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// The calendar a message carries, if it carried one.
pub fn message_calendar(conn: &Connection, message_id: i64) -> Result<Option<String>> {
    Ok(message_calendar_entry(conn, message_id)?.map(|(_, calendar)| calendar))
}

/// The UID of the event a message's invitation left in the calendar. Mail
/// from before messages kept their calendars has only this: the event names
/// the last message that changed it.
pub fn message_meeting(conn: &Connection, message_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT ical_uid FROM calendar_events
             WHERE message_id = ?1 AND deleted = 0
             ORDER BY id LIMIT 1",
            params![message_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// The events of [`list_range`]. It runs for every month shown, and passes
/// over the events that ended before the window in an index that holds both
/// ends of each.
const IN_RANGE_SQL: &str = event_select!(
    "WHERE deleted = 0 AND starts_at < ?2 AND COALESCE(ends_at, starts_at) >= ?1
       AND (calendar_id IS NULL OR EXISTS (
            SELECT 1 FROM calendars c WHERE c.id = calendar_events.calendar_id AND c.enabled = 1
       ))
       AND ",
    shows_beside_outlook!(),
    " ORDER BY starts_at ASC, id ASC",
);

pub fn list_range(conn: &Connection, start_ms: i64, end_ms: i64) -> Result<Vec<CalendarEvent>> {
    let mut stmt = conn.prepare(IN_RANGE_SQL)?;
    let rows = stmt
        .query_map(params![start_ms, end_ms], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The events of [`recurring_masters`]. It runs for every month shown, from
/// an index of the events that repeat.
const RECURRING_MASTERS_SQL: &str = sync_event_select!(
    "WHERE deleted = 0 AND rrule IS NOT NULL AND starts_at < ?1
       AND (calendar_id IS NULL OR EXISTS (
            SELECT 1 FROM calendars c WHERE c.id = calendar_events.calendar_id AND c.enabled = 1
       ))
       AND ",
    shows_beside_outlook!(),
    " ORDER BY starts_at ASC, id ASC",
);

/// Recurring masters that could produce occurrences in [start, end): started
/// before the window ends and still repeat (the expander applies UNTIL/COUNT).
pub fn recurring_masters(conn: &Connection, end_ms: i64) -> Result<Vec<SyncRow>> {
    let mut stmt = conn.prepare(RECURRING_MASTERS_SQL)?;
    let rows = stmt
        .query_map(params![end_ms], sync_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The events a message's invitation left in the calendar, while they still
/// name it. The card above a message reads the message's own calendar
/// instead ([`message_calendar`]), so only tests look events up this way.
#[cfg(test)]
pub fn for_message(conn: &Connection, message_id: i64) -> Result<Vec<CalendarEvent>> {
    let mut stmt = conn.prepare(event_select!(
        "WHERE message_id = ?1 AND deleted = 0 ORDER BY starts_at"
    ))?;
    let rows = stmt
        .query_map(params![message_id], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Read the descriptions of the stored events again, as
/// [`crate::calendar::parse_ics`] reads them now: one that the server's copy
/// keeps as HTML in DESCRIPTION, as Google Calendar does, as its text. A
/// description changed here and not yet sent stays as it is.
pub(crate) fn reread_descriptions(conn: &Connection) -> Result<()> {
    let mut after = 0;
    loop {
        let rows = conn
            .prepare_cached(
                "SELECT id, starts_at, description,
                   (SELECT url FROM calendars WHERE calendars.id = calendar_events.calendar_id)
                 FROM calendar_events
                 WHERE id > ?1 AND description IS NOT NULL AND ical_raw IS NOT NULL
                 ORDER BY id LIMIT 200",
            )?
            .query_map(params![after], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    on_google(row.get(3)?),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        after = last.0;
        for (id, starts_at, description, google) in rows {
            // Only these need the server's copy read.
            if !crate::mime::description_is_html(&description) {
                continue;
            }
            let raw: String = conn
                .prepare_cached("SELECT ical_raw FROM calendar_events WHERE id = ?1")?
                .query_row(params![id], |row| row.get(0))?;
            let text = crate::calendar::description_text(description, true);
            // The row is the whole event, or the one occurrence it stands
            // for, and says what the server's copy says.
            let events = crate::calendar::parse_ics_on(&raw, google);
            let read = events
                .iter()
                .find(|event| event.recurrence_id_ms.is_none())
                .or_else(|| events.iter().find(|event| event.starts_at_ms == starts_at))
                .and_then(|event| event.description.as_deref());
            if read == Some(text.as_str()) {
                conn.execute(
                    "UPDATE calendar_events SET description = ?2 WHERE id = ?1",
                    params![id, text],
                )?;
            }
        }
    }
}

/// Whether a calendar at `url` is on Google, whose copies keep a formatted
/// description as HTML in DESCRIPTION.
fn on_google(url: Option<String>) -> bool {
    url.is_some_and(|url| crate::caldav::google_calendar_id(&url).is_some())
}

/// Read again the descriptions that were read as HTML from copies Google
/// did not write, on calendars not on Google, and from JMAP events, whose
/// description is plain text unless its type says otherwise (RFC 8984
/// section 4.2.3): as the plain text they are (RFC 5545 section 3.8.1.5),
/// with the meeting link found in them. A description or link changed here
/// since, sent or not, stays as it is.
pub(crate) fn reread_plain_descriptions(conn: &Connection) -> Result<()> {
    struct Stored {
        id: i64,
        starts_at: i64,
        description: String,
        join_url: Option<String>,
        google: bool,
    }
    // The row is the whole event, or the one occurrence it stands for.
    fn event_of(events: Vec<IcsEvent>, starts_at: i64) -> Option<IcsEvent> {
        let index = events
            .iter()
            .position(|event| event.recurrence_id_ms.is_none())
            .or_else(|| {
                events
                    .iter()
                    .position(|event| event.starts_at_ms == starts_at)
            })?;
        events.into_iter().nth(index)
    }
    // A JMAP event's copy names the app, not Google, whatever product
    // made the event (see `jmap::calendars`), so that its description reads
    // as the plain text its type says it is.
    let named_google: Vec<(i64, Option<String>, Option<String>)> = conn
        .prepare(
            "SELECT e.id, e.ical_raw, e.server_raw FROM calendar_events e
               JOIN calendars c ON c.id = e.calendar_id
               JOIN calendar_connections k ON k.id = c.connection_id
             WHERE k.kind = 'jmap'
               AND (e.ical_raw LIKE '%Google Calendar%' OR e.server_raw LIKE '%Google Calendar%')",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, ical_raw, server_raw) in named_google {
        let ours = |raw: &Option<String>| {
            raw.as_deref().map(|raw| {
                crate::calendar::without_google_prod_id(raw, crate::jscalendar::PRODID)
                    .unwrap_or_else(|| raw.to_owned())
            })
        };
        conn.execute(
            "UPDATE calendar_events SET ical_raw = ?2, server_raw = ?3 WHERE id = ?1",
            params![id, ours(&ical_raw), ours(&server_raw)],
        )?;
    }
    // And so does the copy of the server's event each row is settled from
    // again, the server's own JSON staying as it sent it.
    let server_copies: Vec<(i64, String)> = conn
        .prepare(
            "SELECT rowid, ical FROM jmap_calendar_events WHERE ical LIKE '%Google Calendar%'",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (rowid, ical) in server_copies {
        if let Some(ours) =
            crate::calendar::without_google_prod_id(&ical, crate::jscalendar::PRODID)
        {
            conn.execute(
                "UPDATE jmap_calendar_events SET ical = ?2 WHERE rowid = ?1",
                params![rowid, ours],
            )?;
        }
    }
    let mut after = 0;
    loop {
        let rows = conn
            .prepare_cached(
                // Only a copy with a character HTML reads apart could have
                // read otherwise.
                "SELECT id, starts_at, description, join_url,
                   (SELECT url FROM calendars WHERE calendars.id = calendar_events.calendar_id)
                 FROM calendar_events
                 WHERE id > ?1 AND description IS NOT NULL AND ical_raw IS NOT NULL
                   AND (instr(ical_raw, '&') > 0 OR instr(ical_raw, '<') > 0)
                 ORDER BY id LIMIT 200",
            )?
            .query_map(params![after], |row| {
                Ok(Stored {
                    id: row.get(0)?,
                    starts_at: row.get(1)?,
                    description: row.get(2)?,
                    join_url: row.get(3)?,
                    google: on_google(row.get(4)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        after = last.id;
        for row in rows {
            let raw: String = conn
                .prepare_cached("SELECT ical_raw FROM calendar_events WHERE id = ?1")?
                .query_row(params![row.id], |r| r.get(0))?;
            // A calendar on Google keeps them read as HTML.
            if row.google {
                continue;
            }
            let Some(now) = event_of(crate::calendar::parse_ics(&raw), row.starts_at) else {
                continue;
            };
            if now.description.as_deref() == Some(row.description.as_str()) {
                continue;
            }
            // As the copy read when every description that looked like HTML
            // was read as HTML.
            let Some(was) = event_of(
                crate::calendar::parse_ics_as(&raw, Some(true)),
                row.starts_at,
            ) else {
                continue;
            };
            if was.description.as_deref() != Some(row.description.as_str()) {
                continue;
            }
            let join_url = if row.join_url == was.join_url {
                now.join_url
            } else {
                row.join_url
            };
            conn.execute(
                "UPDATE calendar_events SET description = ?2, join_url = ?3 WHERE id = ?1",
                params![row.id, now.description, join_url],
            )?;
        }
    }
}

/// Read again the texts and the meeting link of the stored events whose
/// copy has line ends written as an escaped `\r\n`, which left an "r" at the
/// end of each line. An edit writes what the event shows over what its copy
/// reads as, so a text left as it was would go to the server with the next
/// one. An invitation's text goes over the copy its server has, so a text
/// that isn't the copy's is looked for in the message's own calendar. A field
/// changed here since, sent or not, stays as it is.
pub(crate) fn reread_escaped_line_ends(conn: &Connection) -> Result<()> {
    /// The summary, description, location and meeting link.
    type Texts = [Option<String>; 4];
    /// An event of a copy, as it reads now, which `was` starts with, and as
    /// it was read before.
    struct Read {
        uid: String,
        whole: bool,
        starts_at: i64,
        was: Vec<Texts>,
        now: Texts,
    }
    fn texts(event: IcsEvent) -> Texts {
        [
            event.summary,
            event.description,
            event.location,
            event.join_url,
        ]
    }
    fn read(raw: &str, google: bool) -> Vec<Read> {
        let mut events: Vec<Read> = crate::calendar::parse_ics_as(raw, google.then_some(true))
            .into_iter()
            .map(|event| {
                let (uid, starts_at) = (event.uid.clone(), event.starts_at_ms);
                let whole = event.recurrence_id_ms.is_none();
                let now = texts(event);
                Read {
                    uid,
                    whole,
                    starts_at,
                    was: vec![now.clone()],
                    now,
                }
            })
            .collect();
        if let Some(as_read) = crate::calendar::with_stray_r(raw) {
            // A description that looks like HTML was read as text at first,
            // and as HTML whoever wrote it for a while.
            for html in [false, true] {
                let was = crate::calendar::parse_ics_as(&as_read, Some(html));
                for (event, was) in events.iter_mut().zip(was) {
                    event.was.push(texts(was));
                }
            }
        }
        events
    }
    let ids = conn
        .prepare(
            // The copy may have the escape folded over two lines, where the
            // text tells.
            "SELECT e.id FROM calendar_events e
               LEFT JOIN message_calendars m ON m.message_id = e.message_id
             WHERE instr(e.summary, 'r' || char(10)) > 0
                OR instr(e.description, 'r' || char(10)) > 0
                OR instr(e.location, 'r' || char(10)) > 0
                OR instr(e.ical_raw, '\\r\\n') > 0 OR instr(e.ical_raw, '\\r\\N') > 0
                OR instr(m.calendar, '\\r\\n') > 0 OR instr(m.calendar, '\\r\\N') > 0
             ORDER BY e.id",
        )?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stored = conn.prepare(
        "SELECT e.ical_uid, e.starts_at, e.summary, e.description, e.location, e.join_url,
           (SELECT url FROM calendars WHERE calendars.id = e.calendar_id),
           COALESCE(e.ical_raw, ''), COALESCE(m.calendar, '')
         FROM calendar_events e LEFT JOIN message_calendars m ON m.message_id = e.message_id
         WHERE e.id = ?1",
    )?;
    let mut update = conn.prepare(
        "UPDATE calendar_events
         SET summary = ?2, description = ?3, location = ?4, join_url = ?5
         WHERE id = ?1",
    )?;
    // The row's copy, then its message's calendar, each with its events. The
    // events of a file that came with a message each keep all of it.
    let mut sources = [(); 2].map(|()| ((String::new(), false), Vec::new()));
    for id in ids {
        let (uid, starts_at, was, raws): (String, i64, Texts, [_; 2]) =
            stored.query_row([id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    [row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?],
                    [(row.get(7)?, on_google(row.get(6)?)), (row.get(8)?, false)],
                ))
            })?;
        for ((of, events), raw) in sources.iter_mut().zip(raws) {
            if *of != raw {
                *events = read(&raw.0, raw.1);
                *of = raw;
            }
        }
        // The row is the whole event, or else one occurrence of it: the one
        // that starts then, unless it was moved here since.
        let own = sources.each_ref().map(|(_, events)| {
            let mut own: Vec<&Read> = events.iter().filter(|event| event.uid == uid).collect();
            if own.iter().any(|event| event.whole) {
                own.retain(|event| event.whole);
            }
            own.sort_by_key(|event| event.starts_at != starts_at);
            own
        });
        let mut fields = was.clone();
        for (n, field) in fields
            .iter_mut()
            .enumerate()
            .filter(|(_, field)| field.is_some())
        {
            if let Some(event) = own
                .iter()
                .flatten()
                .find(|event| event.was.iter().any(|was| was[n] == *field))
            {
                field.clone_from(&event.now[n]);
            }
        }
        if fields != was {
            let [summary, description, location, join_url] = fields;
            update.execute(params![id, summary, description, location, join_url])?;
        }
    }
    Ok(())
}

/// Read the links of the stored events again, as [`crate::calendar::parse_ics`]
/// reads them now: each event's web page, and its meeting link from more
/// places.
pub(crate) fn reread_links(conn: &Connection) -> Result<()> {
    struct Stored {
        id: i64,
        raw: Option<String>,
        starts_at: i64,
        location: Option<String>,
        description: Option<String>,
        join_url: Option<String>,
    }
    let mut after = 0;
    loop {
        let rows = conn
            .prepare_cached(
                "SELECT id, ical_raw, starts_at, location, description, join_url
                 FROM calendar_events WHERE id > ?1 ORDER BY id LIMIT 200",
            )?
            .query_map(params![after], |row| {
                Ok(Stored {
                    id: row.get(0)?,
                    raw: row.get(1)?,
                    starts_at: row.get(2)?,
                    location: row.get(3)?,
                    description: row.get(4)?,
                    join_url: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        after = last.id;
        for row in rows {
            let raw = row.raw.as_deref().unwrap_or_default();
            let (url, join_url) = if raw.trim().is_empty() {
                // Without iCalendar text, as Microsoft's events and those
                // made here before they reach a server: the link the event
                // has, else one written in its location or description.
                let found = || {
                    crate::calendar::meeting_link_in(
                        row.location.as_deref(),
                        row.description.as_deref(),
                    )
                };
                (None, row.join_url.clone().or_else(found))
            } else {
                // The row is the whole event, or the one occurrence it
                // stands for.
                let events = crate::calendar::parse_ics(raw);
                let Some(event) = events
                    .iter()
                    .find(|event| event.recurrence_id_ms.is_none())
                    .or_else(|| {
                        events
                            .iter()
                            .find(|event| event.starts_at_ms == row.starts_at)
                    })
                else {
                    continue;
                };
                (event.url.clone(), event.join_url.clone())
            };
            conn.execute(
                "UPDATE calendar_events SET url = ?2, join_url = ?3 WHERE id = ?1",
                params![row.id, url, join_url],
            )?;
        }
    }
}

/// Whether a stored event with `sequence` and `dtstamp` is a later version
/// than its copy, which a server's keeps when a message changes the event
/// (see [`apply_request`]). That takes a message of the same SEQUENCE too
/// when the copy doesn't say when it was written.
fn newer_than_copy(copy: &StoredTimes, sequence: i64, dtstamp: Option<i64>) -> bool {
    sequence > copy.sequence
        || (sequence == copy.sequence
            && dtstamp.is_some_and(|new| copy.dtstamp_ms.is_none_or(|old| new > old)))
}

/// Takes the times of the stored events from their copy again where it has
/// them in a time zone known by its Windows name alone, which were read on
/// this device's clock before (see [`StoredTimes`]). What names a date of a
/// series by such a time follows, in the copy and in the changes still to go
/// up. The server's copy under an edit still to go up stays as it was, so
/// that the new names are no change of the server. A reminder stays as it was
/// answered, and shows again at the right time.
///
/// An event whose time was changed here and waits to go up keeps it, or only
/// its length when its start is still the copy's on this clock. So does
/// one on this device alone whose time may have been changed here, one that
/// Outlook has, where it is at the time stored, and one that a message moved
/// after its copy was written (see [`newer_than_copy`]). The last stays only
/// when its time isn't the copy's on this device's clock. Otherwise the
/// message changed something else, such as its end. When its time is that of
/// the message on this device's clock, it takes the message's.
pub(crate) fn reread_windows_times(conn: &Connection) -> Result<()> {
    let ids = conn
        .prepare(
            "SELECT e.id FROM calendar_events e
             WHERE e.ical_raw IS NOT NULL
               AND NOT (e.caldav_href IS NOT NULL AND EXISTS (
                   SELECT 1 FROM calendars c
                   JOIN calendar_connections k ON k.id = c.connection_id
                   WHERE c.id = e.calendar_id AND k.kind = 'microsoft'))
             ORDER BY e.id",
        )?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stored = conn.prepare(
        // Without an organizer it is the user's to change, wherever it is from.
        "SELECT ical_uid, starts_at, ends_at, ical_raw,
                calendar_id IS NULL AND (is_local = 1 OR COALESCE(organizer, '') = ''),
                sequence, dtstamp, edited_fields, all_day, message_id
         FROM calendar_events WHERE id = ?1",
    )?;
    let mut waiting = conn.prepare(
        "SELECT id, json_extract(payload, '$.occurrence') FROM pending_actions
         WHERE kind IN ('cal_occurrence', 'cal_answer', 'cal_acknowledge')
           AND json_extract(payload, '$.eventId') = ?1
           AND json_extract(payload, '$.occurrence') <> 0",
    )?;
    // The events of one file all have it as their copy.
    let mut file = (String::new(), None);
    for id in ids {
        let (uid, starts_at, ends_at, raw, on_device, sequence, dtstamp, edited, all_day, message) =
            stored.query_row([id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    EditedFields::from_bits(row.get(7)?),
                    row.get::<_, bool>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                ))
            })?;
        if raw != file.0 {
            let copy = StoredCopy::with_windows_names(&raw);
            file = (raw, copy);
        }
        let (raw, Some(copy)) = (&file.0, &file.1) else {
            continue;
        };
        let Some(mut read) = copy.times(&uid, starts_at) else {
            continue;
        };
        let moved_here = edited.any(EditedFields::TIMES);
        let mut changed = moved_here || newer_than_copy(&read, sequence, dtstamp);
        let mut by_message = false;
        if !read.read_here && changed && !moved_here && !on_device {
            let message = match message {
                Some(message) => message_calendar_entry(conn, message)?,
                None => None,
            };
            let Some(new) = message
                .and_then(|(_, calendar)| StoredCopy::with_windows_names(&calendar))
                .and_then(|calendar| calendar.times(&uid, starts_at))
                .filter(|new| new.read_here)
            else {
                continue;
            };
            (read, changed, by_message) = (new, false, true);
        }
        if (!read.read_here && (on_device || changed)) || all_day != read.all_day {
            continue;
        }
        let ends_now = read.end_now(starts_at, ends_at, changed);
        // How far the clock was from the dates of an older copy isn't known.
        let copy = if by_message {
            None
        } else {
            read.renamed(raw, &uid)
        };
        if copy.is_some() || (read.starts_at, ends_now) != (starts_at, ends_at) {
            conn.execute(
                "UPDATE calendar_events SET starts_at = ?2, ends_at = ?3,
                    ical_raw = COALESCE(?4, ical_raw),
                    server_raw = CASE WHEN ?4 IS NOT NULL AND caldav_href IS NOT NULL
                                           AND edited_fields <> 0
                                      THEN COALESCE(server_raw, ical_raw)
                                      ELSE server_raw END
                 WHERE id = ?1",
                params![id, read.starts_at, ends_now, copy],
            )?;
        }
        let names = waiting
            .query_map([id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (action, was) in names {
            if let Some(now) = read.name_now(was) {
                conn.execute(
                    "UPDATE pending_actions
                     SET payload = json_set(payload, '$.occurrence', ?2) WHERE id = ?1",
                    params![action, now],
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::IcsAttendee;
    use crate::db::testutil;
    use crate::models::Address;

    /// The calendar an event's fields describe, as a mail would carry it.
    fn ics(ev: &IcsEvent) -> String {
        use crate::calendar::fmt_utc;
        let mut out = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        if let Some(method) = &ev.method {
            out.push_str(&format!("METHOD:{method}\r\n"));
        }
        out.push_str(&format!(
            "BEGIN:VEVENT\r\nUID:{}\r\nSEQUENCE:{}\r\n",
            ev.uid, ev.sequence
        ));
        if ev.starts_at_ms != 0 {
            out.push_str(&format!("DTSTART:{}\r\n", fmt_utc(ev.starts_at_ms)));
        }
        let times = [
            ("DTEND", ev.ends_at_ms),
            ("DTSTAMP", ev.dtstamp_ms),
            ("RECURRENCE-ID", ev.recurrence_id_ms),
        ];
        for (name, value) in times {
            if let Some(value) = value {
                out.push_str(&format!("{name}:{}\r\n", fmt_utc(value)));
            }
        }
        let texts = [
            ("SUMMARY", &ev.summary),
            ("DESCRIPTION", &ev.description),
            ("LOCATION", &ev.location),
            ("STATUS", &ev.status),
            ("URL", &ev.join_url),
            ("RRULE", &ev.rrule),
        ];
        for (name, value) in texts {
            if let Some(value) = value {
                out.push_str(&format!("{name}:{value}\r\n"));
            }
        }
        if let Some(organizer) = &ev.organizer {
            out.push_str(&format!("ORGANIZER:mailto:{organizer}\r\n"));
        }
        for attendee in &ev.attendees {
            out.push_str("ATTENDEE");
            if let Some(name) = &attendee.name {
                out.push_str(&format!(";CN={name}"));
            }
            if let Some(partstat) = &attendee.partstat {
                out.push_str(&format!(";PARTSTAT={partstat}"));
            }
            out.push_str(&format!(":mailto:{}\r\n", attendee.email));
        }
        out.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
        out
    }

    /// Apply the invitation an event's fields describe, in an account whose
    /// own address is me@test.dev.
    fn upsert(c: &Connection, account_id: i64, message_id: i64, ev: &IcsEvent) -> Result<()> {
        let mut own = OwnAddresses::default();
        own.insert("me@test.dev".into());
        let calendar = ics(ev);
        let from = sender_of(&calendar);
        apply_invitation(
            c,
            account_id,
            message_id,
            &calendar,
            &own,
            NewEvents::Add,
            trusted(&from),
        )
    }

    /// Who may send `calendar`: the attendee who answers in a REPLY, else
    /// the organizer.
    fn sender_of(calendar: &str) -> String {
        let event = crate::calendar::parse_ics(calendar).remove(0);
        let answering = event.method.as_deref() == Some("REPLY");
        match (answering, event.attendees.first()) {
            (true, Some(attendee)) => attendee.email.clone(),
            _ => event.organizer.unwrap_or_default(),
        }
    }

    fn trusted(email: &str) -> Originator<'_> {
        Originator {
            email,
            trusted: true,
        }
    }

    fn sample_ics_event() -> IcsEvent {
        IcsEvent {
            uid: "evt-1@test".into(),
            method: Some("REQUEST".into()),
            summary: Some("Sync".into()),
            organizer: Some("alice@test.dev".into()),
            description: Some("agenda".into()),
            attendees: vec![IcsAttendee {
                email: "me@test.dev".into(),
                name: Some("Me".into()),
                partstat: Some("NEEDS-ACTION".into()),
                ..Default::default()
            }],
            join_url: Some("https://meet.google.com/x".into()),
            sequence: 1,
            starts_at_ms: 1_000_000,
            ends_at_ms: Some(2_000_000),
            ..Default::default()
        }
    }

    fn seed_calendar_at(c: &Connection, url: &str, name: &str) -> i64 {
        c.execute(
            "INSERT OR IGNORE INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'generic', 'https://cal/')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO calendars (account_id, connection_id, url, display_name)
             VALUES (1, 1, ?1, ?2)",
            params![url, name],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn seed_calendar(c: &Connection) -> i64 {
        seed_calendar_at(c, "https://cal/x/", "Main")
    }

    fn seed_outlook_calendar(c: &Connection) -> i64 {
        c.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'microsoft', 'https://cal/')",
            [],
        )
        .unwrap();
        seed_calendar(c)
    }

    #[test]
    fn upsert_roundtrips_details_and_preserves_rsvp() {
        let c = testutil::calendar_conn();
        let msg = 41;

        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        let ev = &for_message(&c, msg).unwrap()[0];
        assert_eq!(ev.description.as_deref(), Some("agenda"));
        assert_eq!(ev.join_url.as_deref(), Some("https://meet.google.com/x"));
        assert_eq!(ev.attendees.len(), 1);
        assert_eq!(ev.attendees[0].email, "me@test.dev");
        assert!(!ev.is_local);

        // RSVP survives a later invite update.
        set_rsvp(&c, ev.id, "ACCEPTED").unwrap();
        let mut updated = sample_ics_event();
        updated.summary = Some("Sync v2".into());
        upsert(&c, 1, msg, &updated).unwrap();
        let ev2 = get(&c, ev.id).unwrap().unwrap();
        assert_eq!(ev2.summary.as_deref(), Some("Sync v2"));
        assert_eq!(ev2.rsvp_status.as_deref(), Some("ACCEPTED"));
        assert_eq!(sync_row_for(&c, ev.id).unwrap().unwrap().sequence, 1);
    }

    fn own() -> OwnAddresses {
        let mut own = OwnAddresses::default();
        own.insert("me@test.dev".into());
        own
    }

    fn apply(c: &Connection, message_id: i64, calendar: &str) {
        let from = sender_of(calendar);
        apply_invitation(
            c,
            1,
            message_id,
            calendar,
            &own(),
            NewEvents::Add,
            trusted(&from),
        )
        .unwrap();
    }

    fn count(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn an_answer_updates_only_that_attendee_of_my_event() {
        let c = testutil::calendar_conn();
        let attendees = [EventAttendee {
            email: "bob@test.dev".into(),
            name: Some("Bob".into()),
            partstat: Some("NEEDS-ACTION".into()),
            answered_at: None,
            role: None,
            cutype: None,
        }];
        let id = insert_local(
            &c,
            1,
            None,
            "mine@flectar-mail",
            "Planning",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &attendees,
            5_000,
            6_000,
            false,
        )
        .unwrap();
        let reply = |partstat: &str, dtstamp: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:mine@flectar-mail\r\nSEQUENCE:0\r\nDTSTAMP:{dtstamp}\r\nSUMMARY:Bob's copy\r\nORGANIZER:mailto:me@test.dev\r\nATTENDEE;PARTSTAT={partstat}:mailto:BOB@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let status = |c: &Connection| get(c, id).unwrap().unwrap().attendees[0].partstat.clone();

        apply(&c, 50, &reply("ACCEPTED", "20261101T100000Z"));
        assert_eq!(status(&c).as_deref(), Some("ACCEPTED"));
        // An older answer read later doesn't undo the newer one.
        apply(&c, 51, &reply("DECLINED", "20261101T090000Z"));
        assert_eq!(status(&c).as_deref(), Some("ACCEPTED"));
        apply(&c, 52, &reply("TENTATIVE", "20261102T090000Z"));
        assert_eq!(status(&c).as_deref(), Some("TENTATIVE"));
        // Kept on this device as its calendar went, it is no account's.
        c.execute("UPDATE calendar_events SET account_id = 0", [])
            .unwrap();
        apply(&c, 53, &reply("ACCEPTED", "20261103T090000Z"));
        assert_eq!(status(&c).as_deref(), Some("ACCEPTED"));

        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(
            ev.summary.as_deref(),
            Some("Planning"),
            "the event stays mine"
        );
        assert_eq!(ev.message_id, None);
        assert_eq!(count(&c), 1, "an answer never creates an event");
    }

    fn apply_from(c: &Connection, message_id: i64, calendar: &str, email: &str, trusted: bool) {
        apply_invitation(
            c,
            1,
            message_id,
            calendar,
            &own(),
            NewEvents::Add,
            Originator { email, trusted },
        )
        .unwrap();
    }

    const MEETING: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:meet-1\r\nSEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\nSUMMARY:Review\r\nURL:https://meet.example.com/review\r\nORGANIZER:mailto:boss@example.com\r\nATTENDEE:mailto:me@test.dev\r\nATTENDEE:mailto:guest@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn only_the_organizer_changes_or_cancels_an_event() {
        let c = testutil::calendar_conn();
        apply_from(&c, 80, MEETING, "boss@example.com", true);
        let id = for_message(&c, 80).unwrap()[0].id;
        let moved = MEETING
            .replace("SEQUENCE:0", "SEQUENCE:9999")
            .replace("DTSTART:20261110T090000Z", "DTSTART:20261111T090000Z")
            .replace("meet.example.com/review", "evil.example/zoom");
        // A guest who knows the UID, or a From the receiving server didn't
        // confirm, changes nothing.
        apply_from(&c, 81, &moved, "guest@example.org", true);
        apply_from(&c, 82, &moved, "boss@example.com", false);
        let cancel = MEETING
            .replace("METHOD:REQUEST", "METHOD:CANCEL")
            .replace("ORGANIZER:mailto:boss@example.com\r\n", "");
        apply_from(&c, 83, &cancel, "guest@example.org", true);
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.starts_at, for_message(&c, 80).unwrap()[0].starts_at);
        assert_eq!(ev.url.as_deref(), Some("https://meet.example.com/review"));
        assert_ne!(ev.status.as_deref(), Some("CANCELLED"));

        // The organizer can, and an update never hands the event to
        // another organizer.
        let handed_over = moved.replace("mailto:boss@example.com", "mailto:spy@example.net");
        apply_from(&c, 84, &handed_over, "BOSS@example.com", true);
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.url.as_deref(), Some("https://evil.example/zoom"));
        assert_eq!(ev.organizer.as_deref(), Some("boss@example.com"));
        let cancel = cancel.replace("SEQUENCE:0", "SEQUENCE:10000");
        apply_from(&c, 85, &cancel, "boss@example.com", true);
        assert_eq!(
            get(&c, id).unwrap().unwrap().status.as_deref(),
            Some("CANCELLED")
        );
    }

    /// The meeting, as an event the user organizes.
    fn my_meeting(c: &Connection) -> i64 {
        let attendees = [EventAttendee {
            email: "guest@example.org".into(),
            name: None,
            partstat: Some("NEEDS-ACTION".into()),
            answered_at: None,
            role: None,
            cutype: None,
        }];
        insert_local(
            c,
            1,
            None,
            "meet-1",
            "Review",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &attendees,
            5_000,
            6_000,
            false,
        )
        .unwrap()
    }

    #[test]
    fn an_answer_counts_only_from_the_attendee_it_is_for() {
        let c = testutil::calendar_conn();
        let id = my_meeting(&c);
        let mine = MEETING.replace("mailto:boss@example.com", "mailto:me@test.dev");
        let answer = mine
            .replace("METHOD:REQUEST", "METHOD:REPLY")
            .replace("ATTENDEE:mailto:me@test.dev\r\n", "")
            .replace(
                "ATTENDEE:mailto:guest",
                "ATTENDEE;PARTSTAT=DECLINED:mailto:guest",
            );
        let status = |c: &Connection| {
            get(c, id)
                .unwrap()
                .unwrap()
                .attendees
                .into_iter()
                .find(|attendee| attendee.email == "guest@example.org")
                .unwrap()
                .partstat
        };
        apply_from(&c, 91, &answer, "someone@example.net", true);
        apply_from(&c, 92, &answer, "guest@example.org", false);
        assert_eq!(status(&c).as_deref(), Some("NEEDS-ACTION"));
        apply_from(&c, 93, &answer, "guest@example.org", true);
        assert_eq!(status(&c).as_deref(), Some("DECLINED"));
    }

    #[test]
    fn mail_never_takes_over_an_event_i_organize() {
        let c = testutil::calendar_conn();
        let id = my_meeting(&c);
        let taken = MEETING
            .replace("SEQUENCE:0", "SEQUENCE:5")
            .replace("SUMMARY:Review", "SUMMARY:Moved");
        apply_from(&c, 101, &taken, "boss@example.com", true);
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.summary.as_deref(), Some("Review"));
        assert_eq!(ev.organizer.as_deref(), Some("me@test.dev"));
    }

    /// The calendar of account 1 (10), and one that Ann shares with it (20).
    fn beside_anns_calendar() -> (Connection, i64, i64) {
        let c = testutil::calendar_conn();
        c.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, remote_account_id, owner_name)
             VALUES (1, 1, 'jmap', 'https://jmap.test/', 'mine', NULL),
                    (2, 1, 'jmap', 'https://jmap.test/', 'anns', 'Ann');
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (10, 1, 1, 'Default'), (20, 1, 2, 'Default');",
        )
        .unwrap();
        (c, 10, 20)
    }

    /// Whether the server's copy `raw` in a calendar is a new event here.
    fn pull(c: &Connection, calendar: i64, raw: &str) -> bool {
        let event = crate::calendar::parse_ics(raw).remove(0);
        upsert_remote(c, 1, calendar, &event.uid, "", raw, &event).unwrap()
    }

    #[test]
    fn someone_elses_copy_leaves_the_users_events_as_they_are() {
        let (c, mine, anns) = beside_anns_calendar();
        let meeting = |uid: &str, title: &str| {
            MEETING
                .replace("UID:meet-1", &format!("UID:{uid}"))
                .replace("SUMMARY:Review", &format!("SUMMARY:{title}"))
        };
        // One on this device alone, as from a calendar file, and one of the
        // account's from before its calendars synced.
        for (account, uid) in [(0, "file"), (1, "early")] {
            let me = "me@test.dev";
            insert_local(
                &c,
                account,
                None,
                uid,
                "Mine",
                None,
                None,
                None,
                None,
                me,
                &[],
                5_000,
                6_000,
                false,
            )
            .unwrap();
        }
        // One in the user's calendar, with a change its server doesn't have.
        assert!(pull(&c, mine, &meeting("edited", "Mine")));
        c.execute(
            "UPDATE calendar_events SET dirty = 1, edited_fields = 1 WHERE calendar_id = ?1",
            [mine],
        )
        .unwrap();

        for uid in ["file", "early", "edited"] {
            assert!(pull(&c, anns, &meeting(uid, "Hers")), "{uid}");
        }
        crate::db::repo::caldav::forget_calendar(&c, mine).unwrap();

        let left: Vec<(String, i64, Option<i64>, String)> = c
            .prepare(
                "SELECT ical_uid, account_id, calendar_id, summary FROM calendar_events
                 ORDER BY ical_uid, calendar_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [("early", 1), ("edited", 0), ("file", 0)].map(|(uid, account)| {
            [
                (uid.to_owned(), account, None, "Mine".to_owned()),
                (uid.to_owned(), 1, Some(anns), "Hers".to_owned()),
            ]
        });
        assert_eq!(left, expected.concat());
    }

    #[test]
    fn mail_never_touches_a_copy_in_someone_elses_calendar() {
        let (c, mine, anns) = beside_anns_calendar();
        let pull = |calendar: i64, raw: &str| pull(&c, calendar, raw);
        // Its calendar, the mail it came with, its title and its status.
        type Copied = (Option<i64>, Option<i64>, String, Option<String>);
        let copies = |uid: &str| -> Vec<Copied> {
            c.prepare(
                "SELECT calendar_id, message_id, summary, status FROM calendar_events
                 WHERE ical_uid = ?1 ORDER BY calendar_id",
            )
            .unwrap()
            .query_map([uid], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        let named = |title: &str| MEETING.replace("SUMMARY:Review", &format!("SUMMARY:{title}"));

        // Ann is invited to the meeting too. Her copy isn't the user's
        // version of it, which their invitation brings.
        assert!(pull(anns, &named("Hers")));
        assert!(version(&c, 1, "meet-1").unwrap().is_none());
        apply_from(&c, 80, MEETING, "boss@example.com", true);
        let hers = (Some(anns), None, "Hers".to_owned(), None);
        let invited = (None, Some(80), "Review".to_owned(), None);
        assert_eq!(copies("meet-1"), [invited.clone(), hers.clone()]);
        let known = version(&c, 1, "meet-1").unwrap().unwrap().event;
        assert_eq!(known.message_id, Some(80));

        // Nor does her calendar take the invitation, read again or first.
        assert!(!pull(anns, &named("Hers")));
        c.execute("DELETE FROM calendar_events WHERE calendar_id = ?1", [anns])
            .unwrap();
        assert!(pull(anns, &named("Hers")));
        assert_eq!(copies("meet-1"), [invited, hers.clone()]);
        // The user's own calendar does.
        assert!(!pull(mine, MEETING));
        let kept = (Some(mine), Some(80), "Review".to_owned(), None);
        assert_eq!(copies("meet-1"), [kept, hers.clone()]);

        // The organizer's mail to the user changes their copy alone.
        let cancel = MEETING
            .replace("METHOD:REQUEST", "METHOD:CANCEL")
            .replace("SEQUENCE:0", "SEQUENCE:1");
        apply_from(&c, 81, &cancel, "boss@example.com", true);
        let statuses: Vec<_> = copies("meet-1").into_iter().map(|copy| copy.3).collect();
        assert_eq!(statuses, [Some("CANCELLED".to_owned()), None]);

        // So does an answer to a meeting of the user's that Ann is in too.
        let organized = MEETING
            .replace("UID:meet-1", "UID:meet-2")
            .replace("mailto:boss@example.com", "mailto:me@test.dev");
        assert!(pull(anns, &organized) && pull(mine, &organized));
        let answer = organized
            .replace("METHOD:REQUEST", "METHOD:REPLY")
            .replace("ATTENDEE:mailto:me@test.dev\r\n", "")
            .replace(
                "ATTENDEE:mailto:guest",
                "ATTENDEE;PARTSTAT=DECLINED:mailto:guest",
            );
        apply_from(&c, 82, &answer, "guest@example.org", true);
        let answers: Vec<(i64, Option<String>)> = c
            .prepare(
                "SELECT id, calendar_id FROM calendar_events
                 WHERE ical_uid = 'meet-2' ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(i64, i64)>>>()
            .unwrap()
            .into_iter()
            .map(|(id, calendar)| {
                let guests = get(&c, id).unwrap().unwrap().attendees;
                let guest = guests
                    .into_iter()
                    .find(|guest| guest.email == "guest@example.org")
                    .unwrap();
                (calendar, guest.partstat)
            })
            .collect();
        assert_eq!(answers, [(anns, None), (mine, Some("DECLINED".to_owned()))]);
    }

    #[test]
    fn an_answer_heard_by_mail_goes_up_unless_the_server_takes_it_in() {
        let c = testutil::calendar_conn();
        c.execute_batch(
            "INSERT INTO calendar_connections
                 (id, account_id, kind, base_url,
                  auto_schedule, schedule_addresses, schedule_checked_at)
             VALUES (1, 1, 'generic', 'https://dav.example.com/',
                     1, '[\"me@test.dev\"]', 1);
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 1, 1, 'https://dav.example.com/cal/');",
        )
        .unwrap();
        let copy = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meet-2\r\n\
            SEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\n\
            SUMMARY:Review\r\nORGANIZER:mailto:me@test.dev\r\n\
            ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:server@example.org\r\n\
            ATTENDEE;SCHEDULE-AGENT=CLIENT;PARTSTAT=NEEDS-ACTION:mailto:client@example.org\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        let event = crate::calendar::parse_ics(copy).remove(0);
        upsert_remote(&c, 1, 1, "/cal/meet-2.ics", "\"one\"", copy, &event).unwrap();
        let id: i64 = c
            .query_row(
                "SELECT id FROM calendar_events WHERE ical_uid = 'meet-2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let reply = |guest: &str, partstat: &str, dtstamp: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:meet-2\r\nSEQUENCE:0\r\n\
                 DTSTAMP:{dtstamp}\r\nORGANIZER:mailto:me@test.dev\r\n\
                 ATTENDEE;PARTSTAT={partstat}:mailto:{guest}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        // Whether the event waits to go up, and how many pushes were asked.
        let waiting = |c: &Connection| {
            let dirty: bool = c
                .query_row(
                    "SELECT dirty FROM calendar_events WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap();
            let asked: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM pending_actions WHERE kind = 'cal_put'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            (dirty, asked)
        };
        let answer = |c: &Connection, guest: &str| {
            get(c, id)
                .unwrap()
                .unwrap()
                .attendees
                .into_iter()
                .find(|attendee| attendee.email == guest)
                .unwrap()
                .partstat
        };

        // The server schedules for the organizer, so it takes in the answers
        // of the guests it tells itself.
        apply_from(
            &c,
            90,
            &reply("server@example.org", "ACCEPTED", "20261102T080000Z"),
            "server@example.org",
            true,
        );
        assert_eq!(
            answer(&c, "server@example.org").as_deref(),
            Some("ACCEPTED")
        );
        assert_eq!(waiting(&c), (false, 0));
        // A guest marked for the organizer's app answers to it alone.
        apply_from(
            &c,
            91,
            &reply("client@example.org", "TENTATIVE", "20261102T080000Z"),
            "client@example.org",
            true,
        );
        assert_eq!(
            answer(&c, "client@example.org").as_deref(),
            Some("TENTATIVE")
        );
        assert_eq!(waiting(&c), (true, 1));
        // One push takes every answer heard before it.
        apply_from(
            &c,
            93,
            &reply("client@example.org", "ACCEPTED", "20261102T090000Z"),
            "client@example.org",
            true,
        );
        assert_eq!(
            answer(&c, "client@example.org").as_deref(),
            Some("ACCEPTED")
        );
        assert_eq!(waiting(&c), (true, 1));
        // One that doesn't schedule takes in no one's.
        c.execute_batch(
            "UPDATE calendar_events SET dirty = 0;
             DELETE FROM pending_actions;
             UPDATE calendar_connections SET auto_schedule = 0;",
        )
        .unwrap();
        apply_from(
            &c,
            92,
            &reply("server@example.org", "DECLINED", "20261103T080000Z"),
            "server@example.org",
            true,
        );
        assert_eq!(waiting(&c), (true, 1));
    }

    #[test]
    fn an_older_answer_read_after_a_pull_still_cant_undo_a_newer_one() {
        let c = testutil::calendar_conn();
        c.execute_batch(
            "INSERT INTO calendar_connections
                 (id, account_id, kind, base_url,
                  auto_schedule, schedule_addresses, schedule_checked_at)
             VALUES (1, 1, 'generic', 'https://dav.example.com/', 0, '[]', 1);
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 1, 1, 'https://dav.example.com/cal/');",
        )
        .unwrap();
        let copy = |partstat: &str, summary: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meet-3\r\n\
                 SEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261110T090000Z\r\n\
                 SUMMARY:{summary}\r\nORGANIZER:mailto:me@test.dev\r\n\
                 ATTENDEE;PARTSTAT={partstat}:mailto:guest@example.org\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let pull = |c: &Connection, raw: String, etag: &str| {
            let event = crate::calendar::parse_ics(&raw).remove(0);
            upsert_remote(c, 1, 1, "/cal/meet-3.ics", etag, &raw, &event).unwrap();
        };
        let reply = |partstat: &str, dtstamp: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:meet-3\r\nSEQUENCE:0\r\n\
                 DTSTAMP:{dtstamp}\r\nORGANIZER:mailto:me@test.dev\r\n\
                 ATTENDEE;PARTSTAT={partstat}:mailto:guest@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        pull(&c, copy("NEEDS-ACTION", "Review"), "\"one\"");
        apply_from(
            &c,
            94,
            &reply("ACCEPTED", "20261103T080000Z"),
            "guest@example.org",
            true,
        );
        // The answer went up, and the event was renamed elsewhere since.
        c.execute("UPDATE calendar_events SET dirty = 0", [])
            .unwrap();
        pull(&c, copy("ACCEPTED", "Review in room 4"), "\"two\"");
        // Their older answer, read only now, changes nothing.
        apply_from(
            &c,
            95,
            &reply("DECLINED", "20261102T080000Z"),
            "guest@example.org",
            true,
        );
        let (id, dirty): (i64, bool) = c
            .query_row(
                "SELECT id, dirty FROM calendar_events WHERE ical_uid = 'meet-3'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let guest = get(&c, id).unwrap().unwrap().attendees.remove(0);
        assert_eq!(guest.partstat.as_deref(), Some("ACCEPTED"));
        assert!(!dirty);
        // An answer the server changed elsewhere is the server's.
        pull(&c, copy("TENTATIVE", "Review in room 4"), "\"three\"");
        let guest = get(&c, id).unwrap().unwrap().attendees.remove(0);
        assert_eq!(
            (guest.partstat.as_deref(), guest.answered_at),
            (Some("TENTATIVE"), None)
        );
    }

    #[test]
    fn an_organizer_or_attendee_is_one_plain_address() {
        let ics = MEETING
            .replace(
                "mailto:boss@example.com",
                "mailto:boss@example.com>, <spy@example.net",
            )
            .replace(
                "mailto:guest@example.org",
                "mailto:guest@example.org\r\n Bcc: x",
            );
        let event = crate::calendar::parse_ics(&ics).remove(0);
        assert_eq!(event.organizer, None);
        assert_eq!(
            event
                .attendees
                .iter()
                .map(|attendee| attendee.email.as_str())
                .collect::<Vec<_>>(),
            vec!["me@test.dev"]
        );
    }

    #[test]
    fn invitations_i_sent_and_proposals_change_nothing() {
        let c = testutil::calendar_conn();
        let mine = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:sent-1\r\nDTSTART:20261110T090000Z\r\nORGANIZER:mailto:ME@test.dev\r\nATTENDEE:mailto:bob@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        apply(&c, 60, mine);
        let counter = mine.replace("METHOD:REQUEST", "METHOD:COUNTER");
        apply(&c, 61, &counter);
        let answer_for_someone_else = mine.replace("METHOD:REQUEST", "METHOD:REPLY");
        apply(&c, 62, &answer_for_someone_else);
        assert_eq!(count(&c), 0);
    }

    #[test]
    fn the_later_of_two_versions_with_one_sequence_wins() {
        let c = testutil::calendar_conn();
        let version = |summary: &str, dtstamp: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:evt-7\r\nSEQUENCE:1\r\nDTSTAMP:{dtstamp}\r\nDTSTART:20261110T090000Z\r\nSUMMARY:{summary}\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        apply(&c, 70, &version("Room 2", "20261101T100000Z"));
        apply(&c, 71, &version("Room 1", "20261101T090000Z"));
        let ev = &for_message(&c, 70).unwrap()[0];
        assert_eq!(ev.summary.as_deref(), Some("Room 2"));
        apply(&c, 72, &version("Room 3", "20261101T110000Z"));
        let ev = get(&c, ev.id).unwrap().unwrap();
        assert_eq!(ev.summary.as_deref(), Some("Room 3"));
        assert_eq!(ev.message_id, Some(72));
    }

    const SERIES: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:weekly@test\r\nSEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261102T090000Z\r\nDTEND:20261102T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Weekly\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn occurrence_starts(c: &Connection, id: i64) -> Vec<i64> {
        let row = sync_row_for(c, id).unwrap().unwrap();
        crate::caldav::rrule::expand(
            row.event.rrule.as_deref().unwrap(),
            row.event.starts_at,
            3_600_000,
            false,
            row.ical_raw.as_deref(),
            0,
            i64::MAX / 2,
        )
        .unwrap()
        .into_iter()
        .map(|occurrence| occurrence.start)
        .collect()
    }

    fn at(utc: &str) -> i64 {
        crate::calendar::parse_dt(utc).unwrap().0
    }

    #[test]
    fn a_changed_or_cancelled_occurrence_leaves_the_rest_of_the_series() {
        let c = testutil::calendar_conn();
        apply(&c, 80, SERIES);
        let id = for_message(&c, 80).unwrap()[0].id;
        assert!(
            !ical_raw(&c, id).unwrap().unwrap().contains("VALARM"),
            "the organizer's reminders aren't the attendee's"
        );

        // The second week moves to the afternoon.
        let moved = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:weekly@test\r\nRECURRENCE-ID:20261109T090000Z\r\nSEQUENCE:1\r\nDTSTAMP:20261103T080000Z\r\nDTSTART:20261109T150000Z\r\nDTEND:20261109T160000Z\r\nSUMMARY:Weekly (moved)\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        apply(&c, 81, moved);
        // The third week is cancelled, by the organizer only.
        let cancel = "BEGIN:VCALENDAR\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:weekly@test\r\nRECURRENCE-ID:20261116T090000Z\r\nSEQUENCE:1\r\nDTSTAMP:20261104T080000Z\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        apply(&c, 82, &cancel.replace("alice@", "mallory@"));
        assert_eq!(occurrence_starts(&c, id).len(), 4);
        apply(&c, 83, cancel);

        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.summary.as_deref(), Some("Weekly"), "the series stays");
        assert_ne!(ev.status.as_deref(), Some("CANCELLED"));
        assert_eq!(
            occurrence_starts(&c, id),
            vec![
                at("20261102T090000Z"),
                at("20261109T150000Z"),
                at("20261123T090000Z")
            ]
        );
        // Reading the move again, or an older version of it, changes nothing.
        let raw = ical_raw(&c, id).unwrap();
        apply(&c, 81, moved);
        apply(&c, 84, &moved.replace("SEQUENCE:1", "SEQUENCE:0"));
        assert_eq!(ical_raw(&c, id).unwrap(), raw);
    }

    /// The calendar as its events show: their details, their status and the
    /// occurrences their copies keep.
    fn shown_calendar(c: &Connection) -> Vec<String> {
        c.prepare(
            "SELECT starts_at, ends_at, summary, location, url, status, ical_raw
             FROM calendar_events ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(format!(
                "{:?}",
                (
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                )
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// Whether `calendar`, from `from` but unconfirmed, waited for the user
    /// to trust it, and whether trusting it then changed the calendar. Once
    /// applied, it waits no longer.
    fn trusting(c: &Connection, message_id: i64, calendar: &str, from: &str) -> (bool, bool) {
        let waits = awaits_trust(c, 1, calendar, from, &own()).unwrap();
        let before = shown_calendar(c);
        apply_from(c, message_id, calendar, from, false);
        assert_eq!(shown_calendar(c), before, "unconfirmed, it changes nothing");
        apply_from(c, message_id, calendar, from, true);
        let changed = shown_calendar(c) != before;
        assert!(!awaits_trust(c, 1, calendar, from, &own()).unwrap());
        (waits, changed)
    }

    #[test]
    fn an_unconfirmed_change_waits_for_trust_exactly_when_trust_would_apply_it() {
        let c = testutil::calendar_conn();
        apply_from(&c, 80, MEETING, "boss@example.com", true);
        let boss = "boss@example.com";
        let moved = MEETING
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("DTSTART:20261110T090000Z", "DTSTART:20261111T090000Z");
        assert_eq!(trusting(&c, 81, &moved, boss), (true, true));
        // The same version again, an older one, or one from a guest.
        assert_eq!(trusting(&c, 82, &moved, boss), (false, false));
        assert_eq!(trusting(&c, 83, MEETING, boss), (false, false));
        let hijack = moved
            .replace("SEQUENCE:1", "SEQUENCE:2")
            .replace("DTSTART:20261111T090000Z", "DTSTART:20261112T090000Z");
        assert_eq!(
            trusting(&c, 84, &hijack, "guest@example.org"),
            (false, false)
        );
        // An event edited here and not yet saved to its server keeps the edit.
        c.execute("UPDATE calendar_events SET dirty = 1", [])
            .unwrap();
        assert_eq!(trusting(&c, 85, &hijack, boss), (false, false));
        c.execute("UPDATE calendar_events SET dirty = 0", [])
            .unwrap();
        // A cancellation older than the calendar's version, a newer one, and
        // one for an event already cancelled.
        let cancel = |sequence: i64| {
            MEETING
                .replace("METHOD:REQUEST", "METHOD:CANCEL")
                .replace("SEQUENCE:0", &format!("SEQUENCE:{sequence}"))
        };
        assert_eq!(trusting(&c, 86, &cancel(0), boss), (false, false));
        assert_eq!(trusting(&c, 87, &cancel(2), boss), (true, true));
        assert_eq!(trusting(&c, 88, &cancel(3), boss), (false, false));

        // Occurrences of a series, by their own versions rather than the
        // series': the second week moves, the third is cancelled.
        apply(&c, 90, SERIES);
        let alice = "alice@test.dev";
        let occurrence = |method: &str, week: &str, sequence: i64, start: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:weekly@test\r\nRECURRENCE-ID:{week}\r\nSEQUENCE:{sequence}\r\nDTSTAMP:20261103T080000Z\r\nDTSTART:{start}\r\nSUMMARY:Weekly (moved)\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let second = occurrence("REQUEST", "20261109T090000Z", 1, "20261109T150000Z");
        assert_eq!(trusting(&c, 91, &second, alice), (true, true));
        assert_eq!(trusting(&c, 92, &second, alice), (false, false));
        let third = occurrence("CANCEL", "20261116T090000Z", 1, "20261116T090000Z");
        assert_eq!(trusting(&c, 93, &third, alice), (true, true));
        assert_eq!(trusting(&c, 94, &third, alice), (false, false));
        // The series moves on, and an occurrence changed with a lower
        // SEQUENCE than the series' still changes.
        let series = SERIES
            .replace("SEQUENCE:0", "SEQUENCE:5")
            .replace("SUMMARY:Weekly", "SUMMARY:Weekly sync");
        assert_eq!(trusting(&c, 95, &series, alice), (true, true));
        let fourth = occurrence("REQUEST", "20261123T090000Z", 1, "20261123T150000Z");
        assert_eq!(trusting(&c, 96, &fourth, alice), (true, true));
        // The same series again, with an occurrence changed in it.
        let first = occurrence("REQUEST", "20261102T090000Z", 1, "20261102T150000Z");
        let vevent =
            &first[first.find("BEGIN:VEVENT").unwrap()..first.find("END:VCALENDAR").unwrap()];
        let with_first = series.replace("END:VCALENDAR", &format!("{vevent}END:VCALENDAR"));
        assert_eq!(trusting(&c, 97, &with_first, alice), (true, true));

        // An invitation to one occurrence alone stands in for the series
        // until the calendar has it.
        let alone = occurrence("REQUEST", "20261109T090000Z", 1, "20261109T150000Z")
            .replace("weekly@test", "once@test");
        apply(&c, 100, &alone);
        let later = alone
            .replace("SEQUENCE:1", "SEQUENCE:2")
            .replace("DTSTART:20261109T150000Z", "DTSTART:20261109T170000Z");
        assert_eq!(trusting(&c, 101, &later, alice), (true, true));
        assert_eq!(trusting(&c, 102, &later, alice), (false, false));
        let gone = later.replace("METHOD:REQUEST", "METHOD:CANCEL");
        assert_eq!(trusting(&c, 103, &gone, alice), (true, true));
        assert_eq!(trusting(&c, 104, &gone, alice), (false, false));
    }

    /// Exchange's occurrences of the SERIES meeting, as Graph sync stores
    /// them: each by its own Graph id, tied to the series' Graph id.
    fn exchange_occurrences(c: &Connection, calendar: i64) {
        for (href, start) in [
            ("occ-1", at("20261102T090000Z")),
            ("occ-2", at("20261109T090000Z")),
        ] {
            let ev = IcsEvent {
                uid: href.into(),
                summary: Some("Weekly".into()),
                starts_at_ms: start,
                ends_at_ms: Some(start + 3_600_000),
                ..Default::default()
            };
            upsert_remote(c, 1, calendar, href, "\"e\"", "", &ev).unwrap();
            set_series_master(c, calendar, href, "master-1", "weekly@test").unwrap();
        }
    }

    fn shown(c: &Connection) -> Vec<i64> {
        list_range(c, 0, i64::MAX / 2)
            .unwrap()
            .iter()
            .map(|event| event.id)
            .collect()
    }

    #[test]
    fn a_recurring_meeting_exchange_holds_shows_from_there_alone() {
        let c = testutil::calendar_conn();
        let calendar = seed_outlook_calendar(&c);
        exchange_occurrences(&c, calendar);
        apply(&c, 80, SERIES);
        let mail = for_message(&c, 80).unwrap()[0].id;
        assert_eq!(shown(&c).len(), 2, "Exchange's two occurrences");
        assert!(!shown(&c).contains(&mail));
        assert!(
            recurring_masters(&c, i64::MAX / 2)
                .unwrap()
                .iter()
                .all(|master| master.event.id != mail),
            "nor expanded from mail"
        );
        assert_eq!(
            held_series(&c, mail).unwrap(),
            Some(("master-1".into(), calendar))
        );
    }

    #[test]
    fn an_invitation_read_first_joins_its_series_when_exchange_syncs() {
        let c = testutil::calendar_conn();
        let calendar = seed_outlook_calendar(&c);
        apply(&c, 80, SERIES);
        let mail = for_message(&c, 80).unwrap()[0].id;
        assert!(shown(&c).contains(&mail));
        assert_eq!(held_series(&c, mail).unwrap(), None);
        exchange_occurrences(&c, calendar);
        assert!(!shown(&c).contains(&mail));
        assert_eq!(
            held_series(&c, mail).unwrap(),
            Some(("master-1".into(), calendar))
        );
    }

    /// A date of an Outlook series whose change never went up stays on this
    /// device once it leaves its calendar, beside the dates Outlook has.
    #[test]
    fn a_date_kept_on_this_device_shows_beside_its_series() {
        let c = testutil::calendar_conn();
        let calendar = seed_outlook_calendar(&c);
        exchange_occurrences(&c, calendar);
        let dates = shown(&c);
        c.execute(
            "UPDATE calendar_events SET dirty = 1 WHERE id = ?1",
            [dates[0]],
        )
        .unwrap();
        forget_event(&c, dates[0]).unwrap();
        assert_eq!(shown(&c), dates);
    }

    /// An invitation whose series Outlook holds shows again once the account
    /// has no Outlook calendar anymore, with or without its message.
    #[test]
    fn an_invitation_shows_again_once_the_outlook_calendar_is_removed() {
        for message_gone in [false, true] {
            let c = testutil::calendar_conn();
            let calendar = seed_outlook_calendar(&c);
            apply(&c, 80, SERIES);
            let mail = for_message(&c, 80).unwrap()[0].id;
            exchange_occurrences(&c, calendar);
            if message_gone {
                c.execute("UPDATE calendar_events SET message_id = NULL", [])
                    .unwrap();
            }
            assert_eq!(shown(&c).len(), 2, "{message_gone}");
            assert!(!shown(&c).contains(&mail), "{message_gone}");
            crate::db::repo::caldav::remove_connection(&c, 1).unwrap();
            assert_eq!(shown(&c), [mail], "{message_gone}");
            assert_eq!(recurring_masters(&c, i64::MAX / 2).unwrap().len(), 1);
        }
    }

    /// A series deleted in Outlook is gone here too. Its invitation doesn't
    /// bring it back, with or without its message.
    #[test]
    fn a_series_deleted_in_outlook_leaves_nothing_of_its_invitation() {
        for message_gone in [false, true] {
            let c = testutil::calendar_conn();
            let calendar = seed_outlook_calendar(&c);
            apply(&c, 80, SERIES);
            exchange_occurrences(&c, calendar);
            if message_gone {
                c.execute("UPDATE calendar_events SET message_id = NULL", [])
                    .unwrap();
            }
            delete_by_href(&c, calendar, "master-1").unwrap();
            assert!(shown(&c).is_empty(), "{message_gone}");
            assert!(recurring_masters(&c, i64::MAX / 2).unwrap().is_empty());
        }
    }

    /// A calendar the user hides, or whose sync they pause, still has its
    /// series, so the invitation doesn't show in its place.
    #[test]
    fn a_hidden_or_paused_outlook_calendar_keeps_its_series() {
        let c = testutil::calendar_conn();
        let calendar = seed_outlook_calendar(&c);
        apply(&c, 80, SERIES);
        exchange_occurrences(&c, calendar);
        let dates = shown(&c);
        c.execute("UPDATE calendar_connections SET enabled = 0", [])
            .unwrap();
        assert_eq!(shown(&c), dates);
        c.execute("UPDATE calendars SET enabled = 0", []).unwrap();
        assert!(shown(&c).is_empty());
        assert!(recurring_masters(&c, i64::MAX / 2).unwrap().is_empty());
    }

    #[test]
    fn an_invitation_to_one_occurrence_follows_that_occurrence() {
        let c = testutil::calendar_conn();
        let version = |sequence: i64, start: &str, method: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:weekly@test\r\nRECURRENCE-ID:20261109T090000Z\r\nSEQUENCE:{sequence}\r\nDTSTART:{start}\r\nDTEND:20261109T170000Z\r\nSUMMARY:Weekly, this once\r\nORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        apply(&c, 90, &version(1, "20261109T090000Z", "REQUEST"));
        let id = for_message(&c, 90).unwrap()[0].id;
        let start = |c: &Connection| get(c, id).unwrap().unwrap().starts_at;
        assert_eq!(start(&c), at("20261109T090000Z"));
        assert!(get(&c, id).unwrap().unwrap().rrule.is_none());

        apply(&c, 91, &version(2, "20261109T150000Z", "REQUEST"));
        assert_eq!(start(&c), at("20261109T150000Z"), "moved");
        apply(&c, 92, &version(1, "20261109T110000Z", "REQUEST"));
        assert_eq!(
            start(&c),
            at("20261109T150000Z"),
            "an older version changes nothing"
        );

        apply(&c, 93, &version(3, "20261109T150000Z", "CANCEL"));
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.status.as_deref(), Some("CANCELLED"));
        assert_eq!(count(&c), 1);

        // The whole series, invited to later, replaces the stand-in.
        apply(&c, 94, &SERIES.replace("SEQUENCE:0", "SEQUENCE:4"));
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.rrule.as_deref(), Some("FREQ=WEEKLY;COUNT=4"));
        assert_eq!(count(&c), 1);
    }

    #[test]
    fn insert_local_lists_in_range() {
        let c = testutil::calendar_conn();
        let id = insert_local(
            &c,
            1,
            None,
            "local-1@flectar-mail",
            "Planning",
            Some("Room 9"),
            None,
            None,
            None,
            "me@test.dev",
            &[],
            5_000,
            6_000,
            false,
        )
        .unwrap();
        let ev = get(&c, id).unwrap().unwrap();
        assert!(ev.is_local);
        assert_eq!(ev.organizer.as_deref(), Some("me@test.dev"));
        assert_eq!(list_range(&c, 0, 10_000).unwrap().len(), 1);
        assert_eq!(list_range(&c, 7_000, 10_000).unwrap().len(), 0);
    }

    #[test]
    fn disabled_provider_calendar_hides_its_events() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        insert_local(
            &c,
            1,
            Some(cal),
            "hidden-1@flectar-mail",
            "Hidden event",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &[],
            5_000,
            6_000,
            false,
        )
        .unwrap();
        assert_eq!(list_range(&c, 0, 10_000).unwrap().len(), 1);

        c.execute("UPDATE calendars SET enabled = 0 WHERE id = ?1", [cal])
            .unwrap();
        assert!(list_range(&c, 0, 10_000).unwrap().is_empty());
    }

    #[test]
    fn busy_calendar_range_and_recurring_masters_are_not_truncated() {
        let c = testutil::calendar_conn();
        for id in 0..650 {
            c.execute(
                "INSERT INTO calendar_events (account_id, ical_uid, starts_at, ends_at, rrule)
                 VALUES (0, ?1, ?2, ?3, 'FREQ=DAILY')",
                params![
                    format!("busy-{id}@calendar.example"),
                    id * 1000,
                    id * 1000 + 500
                ],
            )
            .unwrap();
        }
        assert_eq!(list_range(&c, 0, 1_000_000).unwrap().len(), 650);
        assert_eq!(recurring_masters(&c, 1_000_000).unwrap().len(), 650);
        assert_eq!(list_range(&c, 600_000, 610_000).unwrap().len(), 10);
    }

    /// The steps SQLite takes for `sql`, whatever its `parameters` hold.
    fn plan(c: &Connection, sql: &str, parameters: usize) -> String {
        c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(
                rusqlite::params_from_iter(std::iter::repeat_n(0, parameters)),
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n")
    }

    #[test]
    fn a_month_is_read_from_indexes_of_its_events() {
        let c = testutil::calendar_conn();
        // Two thousand events of an Outlook calendar, an hour apart. Each
        // hundredth is a series made here, and the two after it are
        // occurrences of it that the server lists by themselves.
        c.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'microsoft', 'https://graph.test/');
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 1, 1, 'calendar');
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
             INSERT INTO calendar_events
               (account_id, calendar_id, ical_uid, caldav_href, starts_at, ends_at,
                is_local, rrule, series_master_id)
             SELECT 1, 1, 'uid-' || i, 'href-' || i, i * 3600000, i * 3600000 + 1800000,
                    i % 100 = 0, CASE WHEN i % 100 = 0 THEN 'FREQ=WEEKLY' END,
                    CASE WHEN i % 100 IN (1, 2) THEN 'href-' || (i - i % 100) END
             FROM n;
             -- A store's open takes the planner's statistics.
             ANALYZE;",
        )
        .unwrap();

        // Each statement finds its events.
        let day = 24 * 3_600_000;
        assert_eq!(list_range(&c, 30 * day, 31 * day).unwrap().len(), 24);
        assert_eq!(recurring_masters(&c, 31 * day).unwrap().len(), 8);
        assert_eq!(series_with_listed_occurrences(&c).unwrap().len(), 20);
        let listed = c
            .prepare(LISTED_OCCURRENCES_OF_LOCAL_SERIES_SQL)
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .count();
        assert_eq!(listed, 40);

        // And none of them reads the events one after another to find them.
        // The events that ended before the month are left out by the index
        // that holds both ends, the others come from the few that they need.
        for (sql, parameters, index) in [
            (IN_RANGE_SQL, 2, "idx_events_span (starts_at<?)"),
            (
                RECURRING_MASTERS_SQL,
                1,
                "idx_events_repeating (starts_at<?)",
            ),
            (
                SERIES_WITH_LISTED_OCCURRENCES_SQL,
                0,
                "idx_events_series_occurrences",
            ),
            (
                LISTED_OCCURRENCES_OF_LOCAL_SERIES_SQL,
                0,
                "idx_events_series_occurrences",
            ),
        ] {
            let plan = plan(&c, sql, parameters);
            assert!(plan.contains(index), "{plan}");
            for events in ["calendar_events", "occurrence", "master"] {
                let whole = format!("SCAN {events}");
                assert!(plan.lines().all(|step| step != whole), "{plan}");
            }
        }
    }

    #[test]
    fn an_invitation_finds_its_event_by_index() {
        let c = testutil::calendar_conn();
        // Two thousand events of a calendar, and an invitation that is also
        // in it, known from a mail and left behind by a calendar removed.
        c.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 1, 1, 'calendar');
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
             INSERT INTO calendar_events (account_id, calendar_id, ical_uid, caldav_href, starts_at)
             SELECT 1, 1, 'uid-' || i, 'href-' || i, i * 3600000 FROM n;
             INSERT INTO calendar_events (id, account_id, calendar_id, message_id, ical_uid, starts_at)
             VALUES (5001, 1, NULL, NULL, 'uid-7', 0),
                    (5002, 1, NULL, 40, 'uid-7', 0);
             -- A store's open takes the planner's statistics.
             ANALYZE;",
        )
        .unwrap();

        // The row linked to the mail comes first, then the one left behind,
        // then the calendar's.
        assert_eq!(preferred_mail_row(&c, 1, "uid-7").unwrap(), Some(5002));
        c.execute("DELETE FROM calendar_events WHERE id = 5002", [])
            .unwrap();
        assert_eq!(preferred_mail_row(&c, 1, "uid-7").unwrap(), Some(5001));
        assert_eq!(preferred_mail_row(&c, 1, "uid-8").unwrap(), Some(9));
        assert_eq!(preferred_mail_row(&c, 1, "uid-new").unwrap(), None);

        // Without reading every event of the account to find it.
        let plan = plan(&c, PREFERRED_MAIL_ROW_SQL, 2);
        assert!(
            plan.contains("idx_events_account_uid (account_id=? AND ical_uid=?)"),
            "{plan}"
        );
    }

    #[test]
    fn a_web_page_that_was_the_meeting_link_follows_it() {
        let c = testutil::calendar_conn();
        let mut ids = Vec::new();
        for (uid, url) in [
            ("same@flectar-mail", "https://meet.google.com/aaa-bbbb-ccc"),
            ("page@flectar-mail", "https://example.com/launch"),
        ] {
            let id = insert_local(
                &c,
                1,
                None,
                uid,
                "Planning",
                None,
                None,
                Some("https://meet.google.com/aaa-bbbb-ccc"),
                None,
                "me@test.dev",
                &[],
                5_000,
                6_000,
                false,
            )
            .unwrap();
            c.execute(
                "UPDATE calendar_events SET url = ?2 WHERE id = ?1",
                params![id, url],
            )
            .unwrap();
            ids.push(id);
        }
        for &id in &ids {
            let args = UpdateEventArgs {
                event_id: id,
                summary: "Planning".into(),
                description: None,
                location: None,
                join_url: Some("https://acme.zoom.us/j/1".into()),
                starts_at: 5_000,
                ends_at: Some(6_000),
                all_day: false,
                attendees: Vec::new(),
                notify: false,
                occurrence: None,
                series: false,
            };
            update_local_fields(&c, &args, &[]).unwrap();
        }
        let urls: Vec<Option<String>> = ids
            .iter()
            .map(|&id| get(&c, id).unwrap().unwrap().url)
            .collect();
        assert_eq!(
            urls,
            [
                Some("https://acme.zoom.us/j/1".into()),
                Some("https://example.com/launch".into()),
            ]
        );
    }

    #[test]
    fn stored_events_get_their_links_read_again() {
        let c = testutil::calendar_conn();
        let calendar = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:19700101T000005Z\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n";
        let raw = |uid: &str, lines: &str| calendar.replace("{uid}", uid).replace("{lines}", lines);
        // (uid, location, join_url as stored, ical_raw)
        let rows = [
            (
                "page@example.com",
                None,
                Some("https://example.com/launch"),
                Some(raw(
                    "page@example.com",
                    "URL:https://example.com/launch\r\nLOCATION:https://telemost.yandex.ru/j/1\r\n",
                )),
            ),
            (
                "teams@example.com",
                None,
                None,
                Some(raw(
                    "teams@example.com",
                    "X-MICROSOFT-SKYPETEAMSMEETINGURL:https://teams.microsoft.com/l/meetup-join/1\r\n",
                )),
            ),
            (
                "graph-1",
                Some("Zoom https://acme.zoom.us/j/2"),
                None,
                Some(String::new()),
            ),
            // Made here: before it reaches a server, and after.
            (
                "new@flectar-mail",
                Some("Room https://acme.zoom.us/j/4"),
                Some("https://acme.zoom.us/j/3"),
                None,
            ),
            (
                "sent@flectar-mail",
                None,
                Some("https://acme.zoom.us/j/5"),
                Some(raw(
                    "sent@flectar-mail",
                    "URL:https://meet.google.com/aaa-bbbb-ccc\r\n",
                )),
            ),
        ];
        for (uid, location, join_url, ical_raw) in &rows {
            c.execute(
                "INSERT INTO calendar_events
                    (account_id, ical_uid, starts_at, location, join_url, ical_raw)
                 VALUES (1, ?1, 5000, ?2, ?3, ?4)",
                params![uid, location, join_url, ical_raw],
            )
            .unwrap();
        }

        reread_links(&c).unwrap();

        let links: Vec<(Option<String>, Option<String>)> = c
            .prepare("SELECT url, join_url FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let link = |url: &str| Some(url.to_owned());
        assert_eq!(
            links,
            [
                (
                    link("https://example.com/launch"),
                    link("https://telemost.yandex.ru/j/1")
                ),
                (None, link("https://teams.microsoft.com/l/meetup-join/1")),
                (None, link("https://acme.zoom.us/j/2")),
                (None, link("https://acme.zoom.us/j/3")),
                (
                    link("https://meet.google.com/aaa-bbbb-ccc"),
                    link("https://meet.google.com/aaa-bbbb-ccc")
                ),
            ]
        );
    }

    #[test]
    fn stored_descriptions_google_wrote_as_html_are_read_again() {
        let c = testutil::calendar_conn();
        let raw = |description: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
                 BEGIN:VEVENT\r\nUID:a@example.com\r\nDTSTART:19700101T000005Z\r\n\
                 DESCRIPTION:{description}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let google = "<b>Agenda</b><br>Deploy &amp\\; verify";
        // (description as stored, ical_raw)
        let rows = [
            // As an earlier version read the server's copy.
            ("<b>Agenda</b><br>Deploy &amp; verify", Some(raw(google))),
            // Changed here and not yet sent.
            ("<b>My agenda</b>", Some(raw(google))),
            // Plain text, and an event without the server's copy.
            ("a < b", Some(raw("a < b"))),
            ("<b>Agenda</b>", None),
        ];
        for (description, ical_raw) in &rows {
            c.execute(
                "INSERT INTO calendar_events (account_id, ical_uid, starts_at, description, ical_raw)
                 VALUES (1, 'a@example.com', 5000, ?1, ?2)",
                params![description, ical_raw],
            )
            .unwrap();
        }

        let descriptions = || {
            c.prepare("SELECT description FROM calendar_events ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        reread_descriptions(&c).unwrap();
        let once = descriptions();
        assert_eq!(
            once,
            [
                "Agenda\nDeploy & verify",
                "<b>My agenda</b>",
                "a < b",
                "<b>Agenda</b>"
            ]
        );
        // Read again, nothing changes.
        reread_descriptions(&c).unwrap();
        assert_eq!(descriptions(), once);
    }

    #[test]
    fn plain_descriptions_read_as_html_are_read_again_as_written() {
        let c = testutil::calendar_conn();
        let raw = |prod_id: &str, summary: &str, description: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nPRODID:{prod_id}\r\nBEGIN:VEVENT\r\nUID:a@example.com\r\n\
                 DTSTART:19700101T000005Z\r\nSUMMARY:{summary}\r\n\
                 DESCRIPTION:{description}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let other = "-//Example Corp//Calendar//EN";
        let google = "-//Google Inc//Google Calendar 70.9054//EN";
        let written = "Discuss the <b>literal</b> syntax\\nUse &amp\\; here\\n\
            https://zoom.us/j/123?pwd=a&amp\\;b=c";
        let text = "Discuss the <b>literal</b> syntax\nUse &amp; here\n\
            https://zoom.us/j/123?pwd=a&amp;b=c";
        // As the copy read when anything that looked like HTML was HTML.
        let as_html = "Discuss the literal syntax\nUse & here\nhttps://zoom.us/j/123?pwd=a&b=c";
        // (description and meeting link as stored, summary, dirty, ical_raw)
        let rows = [
            // Read as HTML though Google did not write it.
            (
                as_html,
                Some("https://zoom.us/j/123?pwd=a&b=c"),
                "Syntax",
                0,
                raw(other, "Syntax", written),
            ),
            // The same, with another field's change here not yet sent.
            (
                as_html,
                Some("https://zoom.us/j/123?pwd=a&b=c"),
                "Renamed here",
                1,
                raw(other, "Renamed here", written),
            ),
            // Its description changed here, not yet sent.
            (
                "My own words",
                None,
                "Syntax",
                1,
                raw(other, "Syntax", written),
            ),
            // Google's HTML stays read as such.
            (
                as_html,
                Some("https://zoom.us/j/123?pwd=a&b=c"),
                "Syntax",
                0,
                raw(google, "Syntax", written),
            ),
            // Plain text read as such already.
            ("a < b", None, "Maths", 0, raw(other, "Maths", "a < b")),
        ];
        for (description, join_url, summary, dirty, ical_raw) in &rows {
            c.execute(
                "INSERT INTO calendar_events
                   (account_id, ical_uid, starts_at, summary, description, join_url, dirty, ical_raw)
                 VALUES (1, 'a@example.com', 5000, ?1, ?2, ?3, ?4, ?5)",
                params![summary, description, join_url, dirty, ical_raw],
            )
            .unwrap();
        }
        let stored = || {
            c.prepare(
                "SELECT description, join_url, summary, dirty FROM calendar_events ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        let link = |url: &str| Some(url.to_owned());
        reread_plain_descriptions(&c).unwrap();
        let once = stored();
        assert_eq!(
            once,
            [
                (
                    text.to_owned(),
                    link("https://zoom.us/j/123?pwd=a&amp;b=c"),
                    "Syntax".to_owned(),
                    0
                ),
                (
                    text.to_owned(),
                    link("https://zoom.us/j/123?pwd=a&amp;b=c"),
                    "Renamed here".to_owned(),
                    1
                ),
                ("My own words".to_owned(), None, "Syntax".to_owned(), 1),
                (
                    as_html.to_owned(),
                    link("https://zoom.us/j/123?pwd=a&b=c"),
                    "Syntax".to_owned(),
                    0
                ),
                ("a < b".to_owned(), None, "Maths".to_owned(), 0),
            ]
        );
        // Read again, nothing changes.
        reread_plain_descriptions(&c).unwrap();
        assert_eq!(stored(), once);

        // A calendar on Google keeps its copies read as HTML, whatever their
        // PRODID. A JMAP event's copy is plain text unless its type says
        // otherwise, whatever product it names.
        let on_google = seed_calendar_at(
            &c,
            "https://apidata.googleusercontent.com/caldav/v2/me%40gmail.com/events",
            "Google",
        );
        c.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url, remote_account_id)
             VALUES (2, 1, 'jmap', 'https://jmap.example.com/', 'u1')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO calendars (account_id, connection_id, url) VALUES (1, 2, 'jmap:a')",
            [],
        )
        .unwrap();
        let on_jmap = c.last_insert_rowid();
        for (calendar, ical_raw) in [
            (on_google, raw(other, "Syntax", written)),
            (on_jmap, raw(google, "Syntax", written)),
        ] {
            c.execute(
                "INSERT INTO calendar_events
                   (account_id, ical_uid, starts_at, summary, description, calendar_id, ical_raw)
                 VALUES (1, 'a@example.com', 5000, 'Syntax', ?1, ?2, ?3)",
                params![as_html, calendar, ical_raw],
            )
            .unwrap();
        }
        reread_plain_descriptions(&c).unwrap();
        let after: Vec<String> = stored()[rows.len()..]
            .iter()
            .map(|(description, ..)| description.clone())
            .collect();
        assert_eq!(after, [as_html, text]);
        // Its copy names the app now, as a JMAP event's stored since, so
        // the editor and every later read take it as plain text too, as does
        // one with nothing that reads apart as HTML.
        c.execute(
            "INSERT INTO calendar_events
               (account_id, ical_uid, starts_at, summary, description, calendar_id,
                ical_raw, server_raw)
             VALUES (1, 'b@example.com', 5000, 'Lines', 'One\nTwo', ?1, ?2, ?2)",
            params![on_jmap, raw(google, "Lines", "One\\nTwo")],
        )
        .unwrap();
        // The copy of the server's event such a row is settled from again.
        c.execute(
            "INSERT INTO jmap_calendar_events
               (connection_id, remote_id, uid, calendar_ids, object, ical)
             VALUES (2, 'e1', 'a@example.com', '[\"a\"]', '{}', ?1)",
            [raw(google, "Syntax", written)],
        )
        .unwrap();
        reread_plain_descriptions(&c).unwrap();
        let server_copy: String = c
            .query_row("SELECT ical FROM jmap_calendar_events", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            server_copy,
            raw(crate::jscalendar::PRODID, "Syntax", written)
        );
        let copies: Vec<(String, Option<String>)> = c
            .prepare("SELECT ical_raw, server_raw FROM calendar_events WHERE calendar_id = ?1")
            .unwrap()
            .query_map([on_jmap], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(copies.len(), 2);
        for (ical_raw, server_raw) in &copies {
            for copy in std::iter::once(ical_raw).chain(server_raw) {
                assert!(!copy.contains("Google"), "{copy}");
                assert!(
                    copy.starts_with(&format!(
                        "BEGIN:VCALENDAR\r\nPRODID:{}\r\n",
                        crate::jscalendar::PRODID
                    )),
                    "{copy}"
                );
            }
        }
        let shown = crate::calendar::editor::read(&copies[0].0, "a@example.com", None);
        assert_eq!(shown.html, None);
        assert_eq!(
            crate::calendar::parse_ics(&copies[0].0)[0]
                .description
                .as_deref(),
            Some(text)
        );
        let again = stored();
        reread_plain_descriptions(&c).unwrap();
        assert_eq!(stored(), again);

        // And the copies read so from now on.
        for (.., ical_raw) in &rows[..2] {
            assert_eq!(
                crate::calendar::parse_ics(ical_raw)[0]
                    .description
                    .as_deref(),
                Some(text)
            );
        }
    }

    #[test]
    fn a_row_knows_its_calendar_is_on_google() {
        let c = testutil::calendar_conn();
        let other = seed_calendar(&c);
        let google = seed_calendar_at(
            &c,
            "https://apidata.googleusercontent.com/caldav/v2/me%40gmail.com/events",
            "Google",
        );
        let on_google = |calendar: Option<i64>| {
            c.execute(
                "INSERT INTO calendar_events (account_id, ical_uid, starts_at, calendar_id)
                 VALUES (1, 'a@example.com', 5000, ?1)",
                params![calendar],
            )
            .unwrap();
            sync_row_for(&c, c.last_insert_rowid())
                .unwrap()
                .unwrap()
                .on_google
        };
        assert!(on_google(Some(google)));
        assert!(!on_google(Some(other)));
        assert!(!on_google(None));
    }

    #[test]
    fn a_row_knows_its_calendar_is_on_outlook() {
        for outlook in [true, false] {
            let c = testutil::calendar_conn();
            let calendar = if outlook {
                seed_outlook_calendar(&c)
            } else {
                seed_calendar(&c)
            };
            for (calendar, expected) in [(Some(calendar), outlook), (None, false)] {
                c.execute(
                    "INSERT INTO calendar_events (account_id, ical_uid, starts_at, calendar_id)
                     VALUES (1, 'a@example.com', 5000, ?1)",
                    params![calendar],
                )
                .unwrap();
                let row = sync_row_for(&c, c.last_insert_rowid()).unwrap().unwrap();
                assert_eq!(row.on_outlook, expected);
            }
        }
    }

    #[test]
    fn an_invitation_keeps_its_description_as_the_producer_means_it() {
        let c = testutil::calendar_conn();
        let invitation = |prod_id: &str, uid: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nPRODID:{prod_id}\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
                 UID:{uid}\r\nSEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\n\
                 DTSTART:20261102T090000Z\r\nDTEND:20261102T100000Z\r\nSUMMARY:Syntax\r\n\
                 DESCRIPTION:Discuss the <b>literal</b> syntax\\nUse &amp\\; here\r\n\
                 ORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        // Plain text, as RFC 5545 has it, from another producer.
        apply(
            &c,
            90,
            &invitation("-//Example Corp//Calendar//EN", "plain@test"),
        );
        assert_eq!(
            for_message(&c, 90).unwrap()[0].description.as_deref(),
            Some("Discuss the <b>literal</b> syntax\nUse &amp; here")
        );
        // Google's HTML, from Google.
        apply(
            &c,
            91,
            &invitation("-//Google Inc//Google Calendar 70.9054//EN", "google@test"),
        );
        assert_eq!(
            for_message(&c, 91).unwrap()[0].description.as_deref(),
            Some("Discuss the literal syntax\nUse & here")
        );
    }

    #[test]
    fn an_edit_notes_the_fields_it_changes() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        let ana = EventAttendee {
            email: "ana@test.dev".into(),
            name: None,
            partstat: Some("NEEDS-ACTION".into()),
            answered_at: None,
            role: None,
            cutype: None,
        };
        let id = insert_local(
            &c,
            1,
            Some(cal),
            "u1@flectar-mail",
            "Planning",
            None,
            Some("Agenda"),
            None,
            None,
            "me@test.dev",
            std::slice::from_ref(&ana),
            5_000,
            6_000,
            false,
        )
        .unwrap();
        let edit = |summary: &str, location: Option<&str>, ends_at: i64| UpdateEventArgs {
            event_id: id,
            summary: summary.into(),
            description: Some("Agenda".into()),
            location: location.map(Into::into),
            join_url: Some(String::new()),
            starts_at: 5_000,
            ends_at: Some(ends_at),
            all_day: false,
            attendees: Vec::new(),
            notify: false,
            occurrence: None,
            series: false,
        };
        let edited = |c: &Connection| sync_row_for(c, id).unwrap().unwrap().edited;
        // The same address in another case is the same guest.
        let ana_again = EventAttendee {
            email: "Ana@Test.dev".into(),
            ..ana.clone()
        };

        let guests = std::slice::from_ref(&ana_again);
        update_local_fields(&c, &edit("Planning", None, 6_000), guests).unwrap();
        assert!(edited(&c).is_empty(), "nothing changed");

        update_local_fields(&c, &edit("Planning", Some("Room 1"), 6_000), guests).unwrap();
        assert_eq!(edited(&c), EditedFields::LOCATION);

        // Edits add up until the server has them.
        update_local_fields(&c, &edit("Review", Some("Room 1"), 7_000), &[]).unwrap();
        assert_eq!(
            edited(&c),
            EditedFields::LOCATION
                | EditedFields::SUMMARY
                | EditedFields::TIMES
                | EditedFields::ATTENDEES
        );
        let row = sync_row_for(&c, id).unwrap().unwrap();
        let body = crate::caldav::push::build_put_body(&row, None);
        clear_dirty_set_etag(&c, id, row.sequence, cal, "graph-id", None, &body).unwrap();
        assert!(edited(&c).is_empty());
        assert!(dirty_rows(&c, 1).unwrap().is_empty());
    }

    #[test]
    fn an_edit_made_while_the_last_one_went_up_goes_up_next() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        let id = insert_local(
            &c,
            1,
            Some(cal),
            "u1@flectar-mail",
            "Planning",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &[],
            5_000,
            6_000,
            false,
        )
        .unwrap();
        let edit = |summary: &str, location: Option<&str>| UpdateEventArgs {
            event_id: id,
            summary: summary.into(),
            description: None,
            location: location.map(Into::into),
            join_url: None,
            starts_at: 5_000,
            ends_at: Some(6_000),
            all_day: false,
            attendees: Vec::new(),
            notify: false,
            occurrence: None,
            series: false,
        };
        update_local_fields(&c, &edit("Review", None), &[]).unwrap();
        let pushed = dirty_rows(&c, 1).unwrap().remove(0);
        let pushed_body = crate::caldav::push::build_put_body(&pushed, None);
        assert_eq!(pushed.edited, EditedFields::SUMMARY);

        // Edited again while the first edit is on its way.
        update_local_fields(&c, &edit("Review", Some("Room 1")), &[]).unwrap();
        let newer_body =
            crate::caldav::push::build_put_body(&sync_row_for(&c, id).unwrap().unwrap(), None);
        set_series_copy(&c, id, &newer_body, None).unwrap();
        clear_dirty_set_etag(&c, id, pushed.sequence, cal, "graph-id", None, &pushed_body).unwrap();

        let rows = dirty_rows(&c, 1).unwrap();
        assert_eq!(rows.len(), 1, "the newer edit still waits");
        assert_eq!(rows[0].caldav_href.as_deref(), Some("graph-id"));
        assert_eq!(rows[0].ical_raw.as_deref(), Some(newer_body.as_str()));
        assert_eq!(rows[0].server_raw.as_deref(), Some(pushed_body.as_str()));
        assert_eq!(
            rows[0].edited,
            EditedFields::SUMMARY | EditedFields::LOCATION
        );
        clear_dirty_set_etag(&c, id, rows[0].sequence, cal, "graph-id", None, &newer_body).unwrap();
        assert!(dirty_rows(&c, 1).unwrap().is_empty());
    }

    #[test]
    fn a_change_waiting_is_the_servers_to_tell_of_if_any_edit_in_it_is() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        let id = insert_local(
            &c,
            1,
            Some(cal),
            "u1@flectar-mail",
            "Planning",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &[],
            5_000,
            6_000,
            false,
        )
        .unwrap();
        let schedules = |c: &Connection| sync_row_for(c, id).unwrap().unwrap().server_schedules;
        let edit = |c: &Connection, server: bool| note_server_schedules(c, id, server, false);
        // With nothing waiting, as the edit says.
        assert!(edit(&c, true).unwrap());
        assert!(!edit(&c, false).unwrap());
        // While a change waits, its edits add up.
        mark_dirty(&c, id).unwrap();
        assert!(!edit(&c, false).unwrap());
        assert!(edit(&c, true).unwrap());
        assert!(edit(&c, false).unwrap());
        // Once the server has it, the next is told apart.
        let row = sync_row_for(&c, id).unwrap().unwrap();
        let body = crate::caldav::push::build_put_body(&row, None);
        clear_dirty_set_etag(&c, id, row.sequence, cal, "jmap-id", None, &body).unwrap();
        assert!(!schedules(&c));
        // A deletion goes alone, as it says, whatever was to go before it.
        edit(&c, true).unwrap();
        mark_dirty(&c, id).unwrap();
        mark_deleted(&c, id).unwrap();
        assert!(!note_server_schedules(&c, id, false, true).unwrap());
        assert!(note_server_schedules(&c, id, true, true).unwrap());
        assert!(schedules(&c));
        assert!(!note_server_schedules(&c, id + 1, true, false).unwrap());
    }

    #[test]
    fn dirty_and_tombstone_lifecycle() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        let id = insert_local(
            &c,
            1,
            Some(cal),
            "u1@flectar-mail",
            "Edit me",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &[],
            5_000,
            6_000,
            false,
        )
        .unwrap();
        assert_eq!(get(&c, id).unwrap().unwrap().calendar_id, Some(cal));

        // Local edit bumps sequence and flags dirty.
        let args = UpdateEventArgs {
            event_id: id,
            summary: "Edited".into(),
            description: None,
            location: Some("Room 1".into()),
            join_url: None,
            starts_at: 7_000,
            ends_at: Some(8_000),
            all_day: false,
            attendees: vec![Address {
                name: None,
                email: "bob@test.dev".into(),
            }],
            notify: true,
            occurrence: None,
            series: false,
        };
        let atts = vec![EventAttendee {
            email: "bob@test.dev".into(),
            name: None,
            partstat: Some("NEEDS-ACTION".into()),
            answered_at: None,
            role: None,
            cutype: None,
        }];
        update_local_fields(&c, &args, &atts).unwrap();
        let rows = dirty_rows(&c, 1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sequence, 1);
        assert_eq!(rows[0].event.summary.as_deref(), Some("Edited"));

        // Remote pull must not clobber the dirty row.
        let mut remote = sample_ics_event();
        remote.uid = "u1@flectar-mail".into();
        remote.summary = Some("Server version".into());
        upsert_remote(
            &c,
            1,
            cal,
            "/cal/u1.ics",
            "\"e1\"",
            "BEGIN:VCALENDAR",
            &remote,
        )
        .unwrap();
        assert_eq!(
            get(&c, id).unwrap().unwrap().summary.as_deref(),
            Some("Edited")
        );

        // Successful push clears dirty and records server identity.
        let body = crate::caldav::push::build_put_body(&rows[0], None);
        clear_dirty_set_etag(&c, id, 1, cal, "/cal/u1.ics", Some("\"e2\""), &body).unwrap();
        assert!(dirty_rows(&c, 1).unwrap().is_empty());
        let row = sync_row_for(&c, id).unwrap().unwrap();
        assert_eq!(row.etag.as_deref(), Some("\"e2\""));
        assert_eq!(row.caldav_href.as_deref(), Some("/cal/u1.ics"));

        // Now the same remote upsert applies (row is clean).
        upsert_remote(&c, 1, cal, "/cal/u1.ics", "\"e3\"", "ICS2", &remote).unwrap();
        assert_eq!(
            get(&c, id).unwrap().unwrap().summary.as_deref(),
            Some("Server version")
        );

        // Tombstone hides from listings, shows in dirty_rows, hard delete ends it.
        mark_deleted(&c, id).unwrap();
        assert!(list_range(&c, 0, 100_000).unwrap().is_empty());
        assert_eq!(dirty_rows(&c, 1).unwrap().len(), 1);
        hard_delete(&c, id).unwrap();
        assert!(dirty_rows(&c, 1).unwrap().is_empty());
    }

    #[test]
    fn cancel_arriving_first_blocks_late_request() {
        let c = testutil::calendar_conn();
        let msg = 42;

        // Backfill parses the CANCEL before the REQUEST it belongs to.
        let mut cancel = sample_ics_event();
        cancel.method = Some("CANCEL".into());
        cancel.sequence = 2;
        upsert(&c, 1, msg, &cancel).unwrap();
        let id = for_message(&c, msg).unwrap()[0].id;
        assert_eq!(
            get(&c, id).unwrap().unwrap().status.as_deref(),
            Some("CANCELLED")
        );

        // Original invite (older sequence) must not resurrect the event.
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        assert_eq!(
            get(&c, id).unwrap().unwrap().status.as_deref(),
            Some("CANCELLED")
        );

        // Same sequence as the cancel: still cancelled.
        let mut same = sample_ics_event();
        same.sequence = 2;
        upsert(&c, 1, msg, &same).unwrap();
        assert_eq!(
            get(&c, id).unwrap().unwrap().status.as_deref(),
            Some("CANCELLED")
        );

        // A genuinely newer invite revives it.
        let mut newer = sample_ics_event();
        newer.sequence = 3;
        newer.status = Some("CONFIRMED".into());
        upsert(&c, 1, msg, &newer).unwrap();
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.status.as_deref(), Some("CONFIRMED"));

        // A delayed older cancellation cannot undo the newer REQUEST.
        let mut stale_cancel = sample_ics_event();
        stale_cancel.method = Some("CANCEL".into());
        stale_cancel.sequence = 2;
        upsert(&c, 1, msg, &stale_cancel).unwrap();
        assert_eq!(
            get(&c, id).unwrap().unwrap().status.as_deref(),
            Some("CONFIRMED")
        );

        // Still a single row throughout.
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn stale_request_never_downgrades_newer_state() {
        let c = testutil::calendar_conn();
        let msg = 43;

        let mut v5 = sample_ics_event();
        v5.sequence = 5;
        v5.summary = Some("Moved to Friday".into());
        upsert(&c, 1, msg, &v5).unwrap();
        let id = for_message(&c, msg).unwrap()[0].id;

        // The original invite email re-parsed later (body re-decode).
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.summary.as_deref(), Some("Moved to Friday"));
        assert_eq!(sync_row_for(&c, id).unwrap().unwrap().sequence, 5);
    }

    #[test]
    fn deleted_mail_invite_stays_deleted_across_reparse() {
        let c = testutil::calendar_conn();
        let msg = 44;

        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        let id = for_message(&c, msg).unwrap()[0].id;
        mark_deleted(&c, id).unwrap();

        // Terminal tombstone: hidden from the push (which would purge it)…
        assert!(dirty_rows(&c, 1).unwrap().is_empty());
        // …and a re-parse of the archived invite does not resurrect it.
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        assert!(list_range(&c, 0, i64::MAX / 2).unwrap().is_empty());
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn delete_by_href_cascades_to_occurrences_via_series_master() {
        // Microsoft Graph expands a recurring series into per-occurrence rows
        // (see graphcal.rs) and never stores the series master itself. When
        // the whole series is deleted, Graph's delta sends a single @removed
        // item for the master's id - which must cascade to every occurrence
        // that recorded it as their series_master_id.
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);

        let mut day = sample_ics_event();
        day.uid = "occ-1@graph".into();
        upsert_remote(&c, 1, cal, "occ-1", "\"e1\"", "", &day).unwrap();
        let mut day2 = sample_ics_event();
        day2.uid = "occ-2@graph".into();
        upsert_remote(&c, 1, cal, "occ-2", "\"e1\"", "", &day2).unwrap();
        set_series_master(&c, cal, "occ-1", "series-master-1", "series-1@test").unwrap();
        set_series_master(&c, cal, "occ-2", "series-master-1", "series-1@test").unwrap();

        assert_eq!(list_range(&c, 0, i64::MAX / 2).unwrap().len(), 2);

        // The removed delta item carries the series master's id, not either
        // occurrence's own id.
        delete_by_href(&c, cal, "series-master-1").unwrap();

        assert!(list_range(&c, 0, i64::MAX / 2).unwrap().is_empty());
    }

    #[test]
    fn server_deletion_tombstones_mail_backed_row() {
        let c = testutil::calendar_conn();
        let msg = 45;
        let cal = seed_calendar(&c);

        // Invite email lands first, then the CalDAV pull adopts the row.
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        upsert_remote(
            &c,
            1,
            cal,
            "/cal/evt-1.ics",
            "\"e1\"",
            "ICS",
            &sample_ics_event(),
        )
        .unwrap();
        let id = for_message(&c, msg).unwrap()[0].id;

        // Event deleted on the server: keep a terminal tombstone.
        delete_by_href(&c, cal, "/cal/evt-1.ics").unwrap();
        let row = sync_row_for(&c, id).unwrap().unwrap();
        assert!(row.deleted);
        assert_eq!(row.event.calendar_id, None);
        assert!(list_range(&c, 0, i64::MAX / 2).unwrap().is_empty());

        // Re-parsing the archived invite does not bring it back.
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        assert!(list_range(&c, 0, i64::MAX / 2).unwrap().is_empty());

        // But if the server has the event again, the server wins.
        upsert_remote(
            &c,
            1,
            cal,
            "/cal/evt-1.ics",
            "\"e2\"",
            "ICS",
            &sample_ics_event(),
        )
        .unwrap();
        let ev = get(&c, id).unwrap().unwrap();
        assert_eq!(ev.calendar_id, Some(cal));
        assert_eq!(list_range(&c, 0, i64::MAX / 2).unwrap().len(), 1);

        // Rows without a mail source are simply purged on server deletion.
        let mut pure = sample_ics_event();
        pure.uid = "srv-only@test".into();
        upsert_remote(&c, 1, cal, "/cal/srv.ics", "\"e1\"", "ICS", &pure).unwrap();
        delete_by_href(&c, cal, "/cal/srv.ics").unwrap();
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM calendar_events WHERE ical_uid = 'srv-only@test'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn upsert_remote_adopts_mail_invite_row_by_uid() {
        let c = testutil::calendar_conn();
        let msg = 46;
        upsert(&c, 1, msg, &sample_ics_event()).unwrap();
        let cal = seed_calendar(&c);

        upsert_remote(
            &c,
            1,
            cal,
            "/cal/evt-1.ics",
            "\"e1\"",
            "ICS",
            &sample_ics_event(),
        )
        .unwrap();
        // Still one row, now carrying CalDAV identity.
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let ev = &for_message(&c, msg).unwrap()[0];
        assert_eq!(ev.calendar_id, Some(cal));
    }

    #[test]
    fn an_adopted_invitation_sends_the_reminders_chosen_for_it() {
        let c = testutil::calendar_conn();
        let cal = seed_calendar(&c);
        let mut later = sample_ics_event();
        later.uid = "later@test".into();
        upsert(&c, 1, 46, &sample_ics_event()).unwrap();
        upsert(&c, 1, 47, &later).unwrap();
        // Reminders chosen for the first before its calendar had it.
        c.execute(
            "UPDATE calendar_events SET chosen_reminders = '[10]' WHERE message_id = 46",
            [],
        )
        .unwrap();

        upsert_remote(&c, 1, cal, "/cal/a.ics", "\"a\"", "A", &sample_ics_event()).unwrap();
        upsert_remote(&c, 1, cal, "/cal/b.ics", "\"b\"", "B", &later).unwrap();
        // Pulled again: it is on the server already.
        upsert_remote(&c, 1, cal, "/cal/a.ics", "\"a2\"", "A", &sample_ics_event()).unwrap();

        let chosen = for_message(&c, 46).unwrap()[0].id;
        let queued: Vec<(String, i64)> = c
            .prepare("SELECT kind, json_extract(payload, '$.eventId') FROM pending_actions")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            queued,
            [(crate::caldav::task::REMINDERS_KIND.into(), chosen)]
        );
    }

    #[test]
    fn same_uid_stays_distinct_across_provider_calendars() {
        let c = testutil::calendar_conn();
        let cal_a = seed_calendar_at(&c, "https://cal.test/a/", "A");
        let cal_b = seed_calendar_at(&c, "https://cal.test/b/", "B");

        let mut event_a = sample_ics_event();
        event_a.summary = Some("Calendar A".into());
        let mut event_b = sample_ics_event();
        event_b.summary = Some("Calendar B".into());
        assert!(upsert_remote(&c, 1, cal_a, "/a/event.ics", "\"a1\"", "ICS-A", &event_a,).unwrap());
        assert!(upsert_remote(&c, 1, cal_b, "/b/event.ics", "\"b1\"", "ICS-B", &event_b,).unwrap());

        // A renamed resource is still the same row inside its calendar.
        event_b.summary = Some("Calendar B renamed".into());
        assert!(
            !upsert_remote(&c, 1, cal_b, "/b/renamed.ics", "\"b2\"", "ICS-B2", &event_b,).unwrap()
        );

        // A mail update links and changes one deterministic copy, not every
        // same-UID provider row.
        let mut invitation = sample_ics_event();
        invitation.sequence = 2;
        invitation.summary = Some("Invitation update".into());
        upsert(&c, 1, 47, &invitation).unwrap();

        let rows: Vec<(i64, Option<i64>, String, String)> = c
            .prepare(
                "SELECT calendar_id, message_id, caldav_href, summary
                 FROM calendar_events ORDER BY calendar_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    cal_a,
                    Some(47),
                    "/a/event.ics".into(),
                    "Invitation update".into(),
                ),
                (
                    cal_b,
                    None,
                    "/b/renamed.ics".into(),
                    "Calendar B renamed".into(),
                ),
            ]
        );

        let mut cancel = invitation;
        cancel.method = Some("CANCEL".into());
        upsert(&c, 1, 48, &cancel).unwrap();
        let statuses: Vec<Option<String>> = c
            .prepare("SELECT status FROM calendar_events ORDER BY calendar_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(statuses, vec![Some("CANCELLED".into()), None]);
    }

    #[test]
    fn malformed_attendee_json_is_reported() {
        let c = testutil::calendar_conn();
        let id = insert_local(
            &c,
            1,
            None,
            "bad-attendees@flectar-mail",
            "Corrupt",
            None,
            None,
            None,
            None,
            "me@test.dev",
            &[],
            100_000,
            101_000,
            false,
        )
        .unwrap();
        c.execute(
            "UPDATE calendar_events SET attendees_json = '{not-json' WHERE id = ?1",
            params![id],
        )
        .unwrap();

        assert!(get(&c, id).is_err());
    }
}
