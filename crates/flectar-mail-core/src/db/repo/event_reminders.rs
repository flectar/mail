//! What became of the reminder of each occurrence, in the calendar store
//! (see [`crate::Core::dispatch_reminders`]).

use std::collections::HashMap;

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
/// may still show them.
pub fn prune(conn: &Connection, now: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM calendar_reminders
         WHERE ends_at < ?1 AND (shown_at IS NULL OR withdrawn_at IS NOT NULL)",
        params![now - KEEP_MS],
    )?)
}

/// Where the reminders of an event come from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// Its iCalendar text, with its alarms.
    pub raw: Option<String>,
    /// The reminder Microsoft Graph gives it.
    pub reminder_minutes: Option<i64>,
    /// It is in an Outlook calendar, which says whether it reminds.
    pub microsoft: bool,
    /// Its calendar's server has it, so its reminders are the ones there.
    pub on_server: bool,
    /// The reminders chosen for it here, in minutes before it starts, while
    /// its calendar's server doesn't have them, or for good when it is on no
    /// server.
    pub chosen: Option<Vec<i64>>,
}

/// Where the reminders of these events come from.
pub fn sources(conn: &Connection, event_ids: &[i64]) -> Result<HashMap<i64, Source>> {
    let ids = serde_json::to_string(event_ids)?;
    let mut statement = conn.prepare(
        "SELECT e.id, e.ical_raw, e.reminder_minutes,
                EXISTS (SELECT 1 FROM calendars c
                        JOIN calendar_connections k ON k.id = c.connection_id
                        WHERE c.id = e.calendar_id AND k.kind = 'microsoft'),
                e.calendar_id IS NOT NULL AND e.caldav_href IS NOT NULL,
                e.chosen_reminders
         FROM calendar_events e
         WHERE e.id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map(params![ids], |row| {
            Ok((
                row.get(0)?,
                Source {
                    raw: row.get(1)?,
                    reminder_minutes: row.get(2)?,
                    microsoft: row.get(3)?,
                    on_server: row.get(4)?,
                    chosen: minutes_column(row.get(5)?),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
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
            (SELECT calendar_id, series_master_id FROM calendar_events WHERE id = ?1)))";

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

/// The meeting link of an event, as it is now.
pub fn join_url(conn: &Connection, event_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT join_url FROM calendar_events WHERE id = ?1 AND deleted = 0",
            params![event_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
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
