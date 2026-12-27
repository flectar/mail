//! What became of the reminder of each occurrence, in the calendar store
//! (see [`crate::Core::dispatch_reminders`]).

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::Result;

/// The reminder of one occurrence: the alarm it last told of, and what
/// became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderState {
    pub event_id: i64,
    /// The start the series gives the occurrence, or 0 for an event that
    /// doesn't repeat.
    pub occurrence: i64,
    pub account_id: i64,
    /// When the alarm it tells of went off.
    pub due_at: i64,
    /// When the occurrence ends; the row goes some time after.
    pub ends_at: i64,
    /// When the system last showed it.
    pub shown_at: Option<i64>,
    /// When it shows again: snoozed, repeating, or not shown yet.
    pub next_at: Option<i64>,
    /// When it was dismissed or snoozed, or given up unseen.
    pub dismissed_at: Option<i64>,
    /// When the system took it back.
    pub withdrawn_at: Option<i64>,
}

impl ReminderState {
    /// Whether the system shows it, as far as the app knows.
    pub fn on_screen(&self) -> bool {
        self.shown_at.is_some() && self.withdrawn_at.is_none()
    }
}

const COLUMNS: &str = "event_id, occurrence, account_id, due_at, ends_at, shown_at, next_at,
     dismissed_at, withdrawn_at";

fn from_row(row: &Row) -> rusqlite::Result<ReminderState> {
    Ok(ReminderState {
        event_id: row.get(0)?,
        occurrence: row.get(1)?,
        account_id: row.get(2)?,
        due_at: row.get(3)?,
        ends_at: row.get(4)?,
        shown_at: row.get(5)?,
        next_at: row.get(6)?,
        dismissed_at: row.get(7)?,
        withdrawn_at: row.get(8)?,
    })
}

/// Every reminder kept, by event and occurrence. There are few: rows go
/// once their occurrence is over (see [`prune`]).
pub fn all(conn: &Connection) -> Result<HashMap<(i64, i64), ReminderState>> {
    let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM calendar_reminders"))?;
    let rows = statement
        .query_map([], from_row)?
        .map(|row| row.map(|state| ((state.event_id, state.occurrence), state)))
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn get(conn: &Connection, event_id: i64, occurrence: i64) -> Result<Option<ReminderState>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM calendar_reminders WHERE event_id = ?1 AND occurrence = ?2"
            ),
            params![event_id, occurrence],
            from_row,
        )
        .optional()?)
}

/// Keep `state` as the reminder of its occurrence.
pub fn record(conn: &Connection, state: &ReminderState) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT OR REPLACE INTO calendar_reminders ({COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
        ),
        params![
            state.event_id,
            state.occurrence,
            state.account_id,
            state.due_at,
            state.ends_at,
            state.shown_at,
            state.next_at,
            state.dismissed_at,
            state.withdrawn_at,
        ],
    )?;
    Ok(())
}

/// Keep `state` as the reminder of its occurrence, unless the reminder
/// changed since it was `seen`, as an answer to it meanwhile changes it.
pub fn record_unless_changed(
    conn: &Connection,
    seen: Option<&ReminderState>,
    state: &ReminderState,
) -> Result<()> {
    if get(conn, state.event_id, state.occurrence)?.as_ref() == seen {
        record(conn, state)?;
    }
    Ok(())
}

/// Take the reminder down now and show it again at `until`. Returns
/// whether there was one.
pub fn snooze(
    conn: &Connection,
    event_id: i64,
    occurrence: i64,
    now: i64,
    until: i64,
) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE calendar_reminders SET dismissed_at = ?3, next_at = ?4
         WHERE event_id = ?1 AND occurrence = ?2",
        params![event_id, occurrence, now, until],
    )? > 0)
}

/// Take the reminder down for good: it shows again only for an alarm still
/// to go off. Returns whether there was one.
pub fn dismiss(conn: &Connection, event_id: i64, occurrence: i64, now: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE calendar_reminders SET dismissed_at = ?3, next_at = NULL
         WHERE event_id = ?1 AND occurrence = ?2",
        params![event_id, occurrence, now],
    )? > 0)
}

/// Record that the system took these reminders back.
pub fn mark_withdrawn(conn: &Connection, reminders: &[(i64, i64)], now: i64) -> Result<()> {
    let mut statement = conn.prepare(
        "UPDATE calendar_reminders SET withdrawn_at = ?3
         WHERE event_id = ?1 AND occurrence = ?2 AND shown_at IS NOT NULL",
    )?;
    for &(event_id, occurrence) in reminders {
        statement.execute(params![event_id, occurrence, now])?;
    }
    Ok(())
}

/// How long after its occurrence ends a reminder is forgotten. An
/// occurrence moved later is told of again, but not one that ended a day
/// ago.
const KEEP_MS: i64 = 24 * 60 * 60 * 1000;

/// Forget the reminders of occurrences over for a day, unless the system
/// may still show them, and the ones handed to it for those occurrences.
pub fn prune(conn: &Connection, now: i64) -> Result<usize> {
    let forgotten = conn.execute(
        "DELETE FROM calendar_reminders
         WHERE ends_at < ?1 AND (shown_at IS NULL OR withdrawn_at IS NOT NULL)",
        params![now - KEEP_MS],
    )?;
    conn.execute(
        "DELETE FROM calendar_handed_reminders WHERE ends_at < ?1",
        params![now - KEEP_MS],
    )?;
    Ok(forgotten)
}

/// The reminders handed to the system to show at their time by itself, by
/// event, occurrence and that time (see [`hand`]).
pub fn handed(conn: &Connection) -> Result<HashSet<(i64, i64, i64)>> {
    let mut statement =
        conn.prepare("SELECT event_id, occurrence, at FROM calendar_handed_reminders")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One reminder the system holds: its event, occurrence, the time it shows
/// at, and when its occurrence ends.
pub type Handed = (i64, i64, i64, i64);

/// Keep `held` as the reminders the system holds to show after `now`: the
/// others handed to it to show after then were taken back. The ones it
/// showed by now stay until their occurrence is over.
pub fn hand(conn: &mut Connection, held: &[Handed], now: i64) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM calendar_handed_reminders WHERE at > ?1",
        params![now],
    )?;
    {
        let mut insert = tx.prepare(
            "INSERT OR REPLACE INTO calendar_handed_reminders (event_id, occurrence, at, ends_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for &(event_id, occurrence, at, ends_at) in held {
            insert.execute(params![event_id, occurrence, at, ends_at])?;
        }
    }
    prune(&tx, now)?;
    tx.commit()?;
    Ok(())
}

/// Where the reminders of an event come from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// Its iCalendar text, with its alarms. None for an event of a calendar
    /// subscription whose reminders are off.
    pub raw: Option<String>,
    /// The reminder Microsoft Graph gives it.
    pub reminder_minutes: Option<i64>,
    /// Graph returns reminders on instances, while the calendar addresses
    /// locally authored occurrences by master id and RECURRENCE-ID.
    pub instance_minutes: HashMap<i64, Option<i64>>,
    /// It is in an Outlook calendar, which says whether it reminds.
    pub microsoft: bool,
    /// Its calendar's server has it, so its reminders are the ones there.
    pub on_server: bool,
    /// It is in a shared mailbox's calendar on a JMAP server. A team's
    /// members share its reminders, and whoever dismisses or snoozes one
    /// does so for themselves, whatever the server's copy says.
    pub shared: bool,
    /// The reminders chosen for it here, in minutes before it starts, while
    /// its calendar's server doesn't have them, or for good when it is on no
    /// server.
    pub chosen: Option<Vec<i64>>,
}

/// Where the reminders of these events come from.
pub fn sources(conn: &Connection, event_ids: &[i64]) -> Result<HashMap<i64, Source>> {
    let ids = serde_json::to_string(event_ids)?;
    let mut statement = conn.prepare(
        "SELECT e.id,
                CASE WHEN NOT EXISTS (SELECT 1 FROM calendars c
                                      JOIN calendar_subscriptions s
                                        ON s.connection_id = c.connection_id
                                      WHERE c.id = e.calendar_id AND s.reminders = 0)
                     THEN e.ical_raw END,
                e.reminder_minutes,
                EXISTS (SELECT 1 FROM calendars c
                        JOIN calendar_connections k ON k.id = c.connection_id
                        WHERE c.id = e.calendar_id AND k.kind = 'microsoft'),
                e.calendar_id IS NOT NULL AND e.caldav_href IS NOT NULL,
                e.chosen_reminders,
                EXISTS (SELECT 1 FROM calendars c
                        JOIN calendar_connections k ON k.id = c.connection_id
                        WHERE c.id = e.calendar_id AND k.kind = 'jmap' AND c.shared_in = 1)
         FROM calendar_events e
         WHERE e.id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows: HashMap<i64, Source> = statement
        .query_map(params![ids], |row| {
            Ok((
                row.get(0)?,
                Source {
                    raw: row.get(1)?,
                    reminder_minutes: row.get(2)?,
                    instance_minutes: HashMap::new(),
                    microsoft: row.get(3)?,
                    on_server: row.get(4)?,
                    shared: row.get(6)?,
                    chosen: minutes_column(row.get(5)?),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if rows.values().any(|source| source.microsoft) {
        let mut instances = conn.prepare(
            "SELECT m.id, i.ical_raw, i.reminder_minutes FROM calendar_events m
             JOIN calendar_events i ON i.calendar_id = m.calendar_id
                  AND i.series_master_id = m.caldav_href AND i.account_id = m.account_id
             WHERE m.id IN (SELECT value FROM json_each(?1)) AND m.is_local = 1
               AND m.rrule IS NOT NULL AND i.deleted = 0 AND i.ical_raw IS NOT NULL
               AND i.reminder_minutes IS NOT m.reminder_minutes",
        )?;
        let mut instances = instances.query([ids])?;
        while let Some(row) = instances.next()? {
            if let Some(source) = rows.get_mut(&row.get::<_, i64>(0)?)
                && source.microsoft
                && let Some(original) = crate::calendar::parse_ics(&row.get::<_, String>(1)?)
                    .into_iter()
                    .find_map(|event| event.recurrence_id_ms)
            {
                source.instance_minutes.insert(original, row.get(2)?);
            }
        }
    }
    Ok(rows)
}

/// The minutes a chosen-reminders column holds. One this app can't read
/// counts as no choice, so the event's own reminders apply.
pub(crate) fn minutes_column(text: Option<String>) -> Option<Vec<i64>> {
    serde_json::from_str(&text?).ok()
}

/// The event `?1`, and the other occurrences of its series that the
/// calendar has as events of their own, as Outlook gives them: reminders are
/// the series'.
const WITH_ITS_SERIES: &str = "(id = ?1
    OR (series_master_id IS NOT NULL
        AND (calendar_id, series_master_id) =
             (SELECT calendar_id, COALESCE(series_master_id, caldav_href)
                FROM calendar_events WHERE id = ?1)))";

/// Choose the reminders of an event here, in minutes before it starts.
pub fn choose(conn: &Connection, event_id: i64, minutes: &[i64]) -> Result<()> {
    conn.execute(
        &format!("UPDATE calendar_events SET chosen_reminders = ?2 WHERE {WITH_ITS_SERIES}"),
        params![event_id, serde_json::to_string(minutes)?],
    )?;
    Ok(())
}

/// The calendar's server has the reminders `minutes` chosen for an event, so
/// its own reminders apply again, unless another choice came since. An
/// Outlook calendar's reminder is kept as Outlook gives it, the first.
pub fn chosen_reached_server(
    conn: &Connection,
    event_id: i64,
    minutes: &[i64],
    outlook: bool,
) -> Result<()> {
    let minutes = serde_json::to_string(minutes)?;
    if outlook {
        conn.execute(
            &format!(
                "UPDATE calendar_events
                 SET reminder_minutes = (SELECT value FROM json_each(?2) ORDER BY key LIMIT 1)
                 WHERE {WITH_ITS_SERIES}"
            ),
            params![event_id, minutes],
        )?;
    }
    conn.execute(
        &format!(
            "UPDATE calendar_events SET chosen_reminders = NULL
             WHERE {WITH_ITS_SERIES} AND chosen_reminders = ?2"
        ),
        params![event_id, minutes],
    )?;
    Ok(())
}

/// Give an event's calendar server the reminders chosen for it: the
/// calendar cycle carries this out ([`crate::caldav::task::REMINDERS_KIND`]).
pub fn send_choice(conn: &Connection, account_id: i64, event_id: i64) -> Result<()> {
    let payload = serde_json::to_value(crate::caldav::task::QueuedReminders { event_id })?;
    super::actions::enqueue(
        conn,
        account_id,
        crate::caldav::task::REMINDERS_KIND,
        None,
        None,
        &payload,
        None,
    )?;
    Ok(())
}

/// Tell an event's calendar server that its reminder of `occurrence` was
/// dismissed at `at`, or snoozed until `until`, for the user's other
/// devices: the calendar cycle carries this out
/// ([`crate::caldav::task::ACKNOWLEDGE_KIND`]). It takes the place of one
/// for the same occurrence still waiting.
pub fn send_acknowledgement(
    conn: &Connection,
    account_id: i64,
    event_id: i64,
    occurrence: i64,
    at: i64,
    until: Option<i64>,
) -> Result<()> {
    let kind = crate::caldav::task::ACKNOWLEDGE_KIND;
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled'
         WHERE kind = ?1 AND state = 'pending'
           AND json_extract(payload, '$.eventId') = ?2
           AND json_extract(payload, '$.occurrence') = ?3",
        params![kind, event_id, occurrence],
    )?;
    let payload = serde_json::to_value(crate::caldav::task::QueuedAcknowledgement {
        event_id,
        occurrence,
        at,
        until,
    })?;
    super::actions::enqueue(conn, account_id, kind, None, None, &payload, None)?;
    Ok(())
}

/// Follow what the calendar's server says became of a reminder seen as
/// `seen`: dismissed at `now`, or snoozed until `until`. Not when it
/// changed here since, so a dismissal or snooze here, which the server
/// doesn't have yet, stays. Whether it followed.
pub fn follow(
    conn: &Connection,
    seen: &ReminderState,
    now: i64,
    until: Option<i64>,
) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE calendar_reminders SET dismissed_at = ?6, next_at = ?7
         WHERE event_id = ?1 AND occurrence = ?2 AND due_at = ?3
           AND dismissed_at IS ?4 AND next_at IS ?5",
        params![
            seen.event_id,
            seen.occurrence,
            seen.due_at,
            seen.dismissed_at,
            seen.next_at,
            now,
            until,
        ],
    )? > 0)
}

/// When the reminder of the next occurrence of the Outlook series of event
/// `e` goes off, as far as the calendar here has the series: Outlook keeps
/// one reminder for a whole series, which goes on to that occurrence once
/// the reminder before is dismissed (MS-OXORMDR 3.1.4.6.2).
const NEXT_IN_SERIES: &str = "(SELECT MIN(n.starts_at - n.reminder_minutes * 60000)
     FROM calendar_events n
     WHERE n.calendar_id = e.calendar_id AND n.series_master_id = e.series_master_id
       AND n.starts_at > e.starts_at AND n.deleted = 0 AND n.reminder_minutes IS NOT NULL
       AND COALESCE(n.status, '') <> 'CANCELLED')";

/// When the reminder of the next occurrence of the Outlook series of event
/// `event_id` goes off (see [`NEXT_IN_SERIES`]).
pub fn next_in_series(conn: &Connection, event_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            &format!("SELECT {NEXT_IN_SERIES} FROM calendar_events e WHERE e.id = ?1"),
            params![event_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

/// A reminder here of an event in an Outlook calendar, with what Outlook is
/// asked about it by (see [`crate::graphcal::follow_reminders`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlookReminder {
    pub state: ReminderState,
    pub connection_id: i64,
    /// Its calendar, here and in Graph.
    pub calendar_id: i64,
    pub calendar: String,
    /// The event in Graph, and its series when it is an occurrence of one:
    /// Outlook keeps a series' reminder on its master.
    pub event: String,
    pub series: Option<String>,
    /// When the reminder of the series' next occurrence goes off (see
    /// [`NEXT_IN_SERIES`]).
    pub next_in_series: Option<i64>,
}

/// The reminders here of account `account_id` that Outlook may have
/// dismissed or snoozed elsewhere: of events in its Outlook calendars, on
/// screen or snoozed, until their occurrence ends. Not of an all-day event,
/// whose reminder Outlook times in a zone the app doesn't know, nor of one
/// whose dismissal or snooze here Outlook doesn't have yet.
pub fn outlook_reminders(
    conn: &Connection,
    account_id: i64,
    now: i64,
) -> Result<Vec<OutlookReminder>> {
    let mut statement = conn.prepare(&format!(
        "SELECT r.event_id, r.occurrence, r.account_id, r.due_at, r.ends_at, r.shown_at,
                r.next_at, r.dismissed_at, r.withdrawn_at, c.connection_id, c.id, c.url,
                e.caldav_href, e.series_master_id, {NEXT_IN_SERIES}
         FROM calendar_reminders r
         JOIN calendar_events e ON e.id = r.event_id
         JOIN calendars c ON c.id = e.calendar_id
         JOIN calendar_connections k ON k.id = c.connection_id
         WHERE r.account_id = ?1 AND k.kind = 'microsoft' AND r.ends_at > ?2
           AND e.deleted = 0 AND e.all_day = 0 AND e.caldav_href IS NOT NULL
           AND ((r.shown_at IS NOT NULL AND r.withdrawn_at IS NULL AND r.dismissed_at IS NULL)
                OR (r.dismissed_at IS NOT NULL AND r.next_at > ?2))
           AND NOT EXISTS (SELECT 1 FROM pending_actions a
                           WHERE a.kind = ?3 AND a.state IN ('pending', 'inflight')
                             AND json_extract(a.payload, '$.eventId') = r.event_id)
         ORDER BY r.event_id, r.occurrence"
    ))?;
    let rows = statement
        .query_map(
            params![account_id, now, crate::caldav::task::ACKNOWLEDGE_KIND],
            |row| {
                Ok(OutlookReminder {
                    state: from_row(row)?,
                    connection_id: row.get(9)?,
                    calendar_id: row.get(10)?,
                    calendar: row.get(11)?,
                    event: row.get(12)?,
                    series: row.get(13)?,
                    next_in_series: row.get(14)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The meeting link of an event, as it is now: of its occurrence
/// `occurrence` (0 for an event that doesn't repeat), which has the link of
/// its own VEVENT when it was changed on its own.
pub fn join_url(conn: &Connection, event_id: i64, occurrence: i64) -> Result<Option<String>> {
    let Some((join_url, raw)) = conn
        .query_row(
            "SELECT join_url, ical_raw FROM calendar_events WHERE id = ?1 AND deleted = 0",
            params![event_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    let changed = raw.as_deref().filter(|_| occurrence != 0).and_then(|raw| {
        crate::calendar::parse_ics(raw)
            .into_iter()
            .find(|vevent| vevent.is_occurrence(occurrence))
    });
    Ok(match changed {
        Some(vevent) => vevent.join_url,
        None => join_url,
    }
    .filter(|url| !url.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    fn state(event_id: i64, ends_at: i64) -> ReminderState {
        ReminderState {
            event_id,
            occurrence: 0,
            account_id: 1,
            due_at: 100,
            ends_at,
            shown_at: Some(100),
            next_at: None,
            dismissed_at: None,
            withdrawn_at: None,
        }
    }

    #[test]
    fn keeps_snoozes_dismissals_and_withdrawals() {
        let c = testutil::calendar_conn();
        record(&c, &state(1, 1_000)).unwrap();
        assert!(get(&c, 1, 0).unwrap().unwrap().on_screen());

        assert!(snooze(&c, 1, 0, 200, 500).unwrap());
        let snoozed = get(&c, 1, 0).unwrap().unwrap();
        assert_eq!(
            (snoozed.dismissed_at, snoozed.next_at),
            (Some(200), Some(500))
        );
        mark_withdrawn(&c, &[(1, 0)], 210).unwrap();
        assert!(!get(&c, 1, 0).unwrap().unwrap().on_screen());

        assert!(dismiss(&c, 1, 0, 300).unwrap());
        let dismissed = get(&c, 1, 0).unwrap().unwrap();
        assert_eq!(
            (dismissed.dismissed_at, dismissed.next_at),
            (Some(300), None)
        );
        assert!(!dismiss(&c, 2, 0, 300).unwrap(), "no reminder to dismiss");
    }

    #[test]
    fn forgets_reminders_a_day_after_their_occurrence_unless_on_screen() {
        let c = testutil::calendar_conn();
        let day = KEEP_MS;
        record(&c, &state(1, 1_000)).unwrap();
        record(&c, &state(2, 1_000)).unwrap();
        mark_withdrawn(&c, &[(2, 0)], 1_500).unwrap();
        record(&c, &state(3, 5 * day)).unwrap();
        assert_eq!(prune(&c, 1_000 + day + 1).unwrap(), 1);
        let left: Vec<_> = all(&c).unwrap().into_keys().map(|(id, _)| id).collect();
        assert!(left.contains(&1), "still on screen");
        assert!(left.contains(&3), "not over yet");
    }
}
