//! Calendar files (.ics): taking in the events of one, as another program
//! exported them, and writing the events of a calendar to one.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::Core;
use crate::caldav::push::build_put_body;
use crate::calendar::collection::{self, CalendarFile};
use crate::calendar::{IcsEvent, lone_occurrence};
use crate::db::repo::{self, calendar::shows_beside_outlook};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::graphcal::{series_uid, takes_copy};
use crate::models::{Calendar, CalendarConnectionKind, EventImport, EventImportPreview};

pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

impl Core {
    /// What importing a calendar file would do.
    pub async fn preview_event_import(&self, file: Vec<u8>) -> Result<EventImportPreview> {
        let Some(file) = read(file).await? else {
            return Ok(EventImportPreview {
                too_large: true,
                ..EventImportPreview::default()
            });
        };
        Ok(EventImportPreview {
            events: file.events.len(),
            unreadable: file.unreadable,
            not_in_outlook: file
                .events
                .iter()
                .filter(|(event, copy)| {
                    !takes_copy(copy, &event.uid, event.rrule.as_deref(), event.starts_at_ms)
                })
                .count(),
            too_large: false,
        })
    }

    /// Add the events of a calendar file to a calendar, or without one to
    /// this device. Those the calendar has already stay as they are, and
    /// guests are left out, so that no server invites them. What an Outlook
    /// calendar can't take stays on this device.
    pub async fn import_events(
        &self,
        file: Vec<u8>,
        calendar_id: Option<i64>,
    ) -> Result<EventImport> {
        let file = read(file)
            .await?
            .ok_or_else(|| CoreError::Other("the file is larger than 32 MB".into()))?;
        let unreadable = file.unreadable;
        let (account_id, added) = self
            .calendar_db
            .write(move |conn| import(conn, calendar_id, &file))
            .await?;
        self.events_changed(account_id, !added.is_empty()).await;
        Ok(EventImport { added, unreadable })
    }

    /// Take back an import: remove the events it added, those on a server
    /// from there too.
    pub async fn undo_event_import(&self, added: Vec<i64>) -> Result<()> {
        let accounts = self
            .calendar_db
            .write(move |conn| take_back(conn, &added))
            .await?;
        for account_id in accounts {
            self.events_changed(account_id, true).await;
        }
        Ok(())
    }

    async fn events_changed(&self, account_id: i64, reminders: bool) {
        self.nudge_cal(Some(account_id)).await;
        if reminders {
            self.bus.emit(CoreEvent::RemindersChanged);
        }
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
    }

    /// A calendar as a file, or without one the events that are on this
    /// device only. None when it has no events.
    pub async fn export_events(&self, calendar_id: Option<i64>) -> Result<Option<String>> {
        self.calendar_db
            .read(move |conn| exported(conn, calendar_id))
            .await
    }
}

/// The events of a calendar file, or None when it is too large.
async fn read(file: Vec<u8>) -> Result<Option<CalendarFile>> {
    if file.len() > MAX_FILE_BYTES {
        return Ok(None);
    }
    crate::tasks::spawn_blocking(move || collection::read_within(&file, 2 * MAX_FILE_BYTES))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))
}

/// Wakes the account's calendar task for all the changes to its events at
/// once: it goes by the events, and takes only so many actions in a cycle.
fn queue_one(conn: &Connection, account_id: i64, kind: &str, event_id: i64) -> Result<()> {
    let payload = serde_json::json!({ "eventId": event_id });
    repo::actions::enqueue(conn, account_id, kind, None, None, &payload, None)?;
    Ok(())
}

/// An event the calendar has: its row, whether it is deleted, and whether it
/// was made here.
type Known = (i64, bool, bool);

fn known(row: &rusqlite::Row<'_>) -> rusqlite::Result<Known> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

/// What says that two single events are one: title, start, end and whether
/// they last whole days.
type Single = (String, i64, i64, bool);

/// The events of an Outlook calendar that a file may have, most of them
/// under another UID: Outlook gives each new one a UID of its own.
#[derive(Default)]
struct InOutlook {
    /// Those with the UID of one in the file, as their own or their series'.
    by_uid: HashMap<String, Known>,
    singles: HashMap<Single, Vec<Known>>,
}

impl InOutlook {
    fn of(conn: &Connection, calendar_id: i64, file: &CalendarFile) -> Result<Self> {
        let mut uids: HashSet<Cow<'_, str>> = HashSet::new();
        for (event, copy) in &file.events {
            let series = series_of(event, copy).unwrap_or(&event.uid);
            uids.insert(series.into());
            uids.insert(series_uid(series).into());
            uids.insert(event.uid.as_str().into());
        }
        let mut events = Self::default();
        // Those that aren't deleted last, as they count before the others.
        let mut statement = conn.prepare(
            "SELECT id, deleted, is_local AND message_id IS NULL, ical_uid, series_uid,
                    COALESCE(summary, ''), starts_at, ends_at, all_day,
                    rrule IS NULL AND series_master_id IS NULL
                      AND (deleted = 0 OR (is_local = 1 AND message_id IS NULL))
             FROM calendar_events WHERE calendar_id = ?1 ORDER BY deleted DESC",
        )?;
        let mut rows = statement.query([calendar_id])?;
        while let Some(row) = rows.next()? {
            let known = known(row)?;
            let uid: String = row.get(3)?;
            let named = uids.contains(uid.as_str());
            for uid in [Some(uid), row.get(4)?].into_iter().flatten() {
                if uids.contains(uid.as_str()) {
                    events.by_uid.insert(uid, known);
                }
            }
            if !named && row.get(9)? {
                let single = Self::single(row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?);
                events.singles.entry(single).or_default().push(known);
            }
        }
        Ok(events)
    }

    /// The event or series of that UID, or an occurrence of it.
    fn of_uid(&self, uid: &str) -> Option<Known> {
        let known = self.by_uid.get(uid);
        known.or_else(|| self.by_uid.get(&series_uid(uid))).copied()
    }

    /// One without an end gets one in Outlook, as [`crate::graphcal`] says.
    fn single(title: String, starts_at: i64, ends_at: Option<i64>, all_day: bool) -> Single {
        let ends_at = ends_at.unwrap_or(starts_at + 1_800_000);
        (title.trim().to_owned(), starts_at, ends_at, all_day)
    }

    /// The event here that `event` is, which counts for one of the file.
    fn take(&mut self, event: &IcsEvent) -> Option<Known> {
        let by_uid = self.of_uid(&event.uid);
        if by_uid.is_some() || event.rrule.is_some() {
            return by_uid;
        }
        let single = Self::single(
            event.summary.clone().unwrap_or_default(),
            event.starts_at_ms,
            event.ends_at_ms,
            event.all_day,
        );
        self.singles.get_mut(&single).and_then(Vec::pop)
    }
}

/// The UID of the series that `event` is one occurrence of, when a file has
/// it without that.
fn series_of<'a>(event: &'a IcsEvent, copy: &str) -> Option<&'a str> {
    let (series, _) = lone_occurrence::parts(&event.uid)?;
    lone_occurrence::Kept::of(&event.uid, copy).map(|_| series)
}

/// The account the events went to, and those that are new there.
fn import(
    conn: &mut Connection,
    calendar_id: Option<i64>,
    file: &CalendarFile,
) -> Result<(i64, Vec<i64>)> {
    let tx = conn.transaction()?;
    let calendar: Option<Calendar> = calendar_id
        .map(|id| {
            repo::caldav::get_calendar(&tx, id)?
                .filter(|calendar| calendar.enabled && !calendar.read_only)
                .ok_or_else(|| CoreError::NotFound("calendar".into()))
        })
        .transpose()?;
    let mut in_outlook = calendar
        .as_ref()
        .filter(|calendar| calendar.kind == CalendarConnectionKind::Microsoft)
        .map(|calendar| InOutlook::of(&tx, calendar.id, file))
        .transpose()?;
    // What mail brought is the user's, and in none of the calendars that
    // others share with them.
    let with_mail = calendar
        .as_ref()
        .is_none_or(|calendar| calendar.owner.is_none());
    let mut added = Vec::new();
    let mut went_to = HashSet::new();
    let mut goes_up = None;
    for (event, copy) in &file.events {
        let there = in_outlook.as_mut().and_then(|outlook| outlook.take(event));
        let takes = calendar.as_ref().filter(|_| {
            in_outlook.is_none()
                || there.is_some()
                || takes_copy(copy, &event.uid, event.rrule.as_deref(), event.starts_at_ms)
        });
        let account_id = takes.map_or(0, |calendar| calendar.account_id);
        let calendar_id = takes.map(|calendar| calendar.id);
        // An event known from mail counts, but not one the user removed,
        // which only a mark is left of, or one that shows from Outlook alone.
        let known = match there {
            Some(there) => Some(there),
            None => tx
                .query_row(
                    concat!(
                        "SELECT id, deleted, is_local AND message_id IS NULL
                         FROM calendar_events
                         WHERE account_id = ?1 AND ical_uid = ?2
                           AND (calendar_id = ?3
                                OR (calendar_id IS NULL AND deleted = 0 AND ?4))
                           AND ",
                        shows_beside_outlook!(),
                        " ORDER BY deleted LIMIT 1"
                    ),
                    params![account_id, event.uid, calendar_id, with_mail],
                    known,
                )
                .optional()?,
        };
        // The series there has the occurrence already.
        if known.is_none()
            && let Some(series) = series_of(event, copy)
        {
            let has_series = match in_outlook.as_ref().and_then(|there| there.of_uid(series)) {
                Some((_, deleted, _)) => !deleted,
                None => tx.query_row(
                    concat!(
                        "SELECT EXISTS (
                           SELECT 1 FROM calendar_events
                           WHERE account_id = ?1 AND ical_uid = ?2 AND deleted = 0
                             AND (calendar_id = ?3 OR (calendar_id IS NULL AND ?4))
                             AND ",
                        shows_beside_outlook!(),
                        ")"
                    ),
                    params![account_id, series, calendar_id, with_mail],
                    |row| row.get(0),
                )?,
            };
            if has_series {
                continue;
            }
        }
        let id = match known {
            // Its import was taken back, which its server hasn't heard yet.
            Some((id, true, true)) => {
                tx.execute(
                    "UPDATE calendar_events SET deleted = 0, status = ?2, dirty = 1 WHERE id = ?1",
                    params![id, event.status],
                )?;
                id
            }
            Some(_) => continue,
            None => {
                // What goes to Outlook is told apart from an earlier import
                // of the same event there (see `graph::GraphEvent::made`).
                let copy = if in_outlook.is_some() && calendar_id.is_some() {
                    Cow::Owned(crate::calendar::created_now(copy))
                } else {
                    Cow::Borrowed(copy.as_str())
                };
                tx.execute(
                    "INSERT INTO calendar_events
                        (account_id, calendar_id, ical_uid, ical_raw, summary, location,
                         description, join_url, url, sequence, rrule, tzid, starts_at, ends_at,
                         all_day, status, is_local, dirty)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1,?17)",
                    params![
                        account_id,
                        calendar_id,
                        event.uid,
                        copy,
                        event.summary,
                        event.location,
                        event.description,
                        event.join_url,
                        event.url,
                        event.sequence,
                        event.rrule,
                        event.tzid,
                        event.starts_at_ms,
                        event.ends_at_ms,
                        event.all_day as i64,
                        event.status,
                        calendar_id.is_some(),
                    ],
                )?;
                tx.last_insert_rowid()
            }
        };
        if calendar_id.is_some() {
            goes_up.get_or_insert((account_id, id));
        }
        added.push(id);
        went_to.insert(calendar_id);
    }
    if let Some((account_id, id)) = goes_up {
        queue_one(&tx, account_id, "cal_put", id)?;
    }
    // What came in is to be seen where it was put.
    for calendar_id in went_to {
        repo::caldav::set_calendar_in_view(&tx, calendar_id, true)?;
    }
    tx.commit()?;
    let account_id = calendar.map_or(0, |calendar| calendar.account_id);
    Ok((account_id, added))
}

/// Removes the events `added` by an import, and says whose they were.
fn take_back(conn: &mut Connection, added: &[i64]) -> Result<Vec<i64>> {
    let tx = conn.transaction()?;
    let mut accounts: Vec<i64> = Vec::new();
    for id in added {
        let Some(row) = repo::calendar::sync_row_for(&tx, *id)?.filter(|row| !row.deleted) else {
            continue;
        };
        let account_id = row.event.account_id;
        // One that isn't on its server yet may be on its way there now, so
        // that its removal waits for the task as well.
        if row.event.calendar_id.is_some() {
            repo::calendar::mark_deleted(&tx, *id)?;
        } else {
            repo::calendar::hard_delete(&tx, *id)?;
        }
        if !accounts.contains(&account_id) {
            accounts.push(account_id);
            if row.event.calendar_id.is_some() {
                queue_one(&tx, account_id, "cal_delete", *id)?;
            }
        }
    }
    tx.commit()?;
    Ok(accounts)
}

fn exported(conn: &Connection, calendar_id: Option<i64>) -> Result<Option<String>> {
    let on_google = crate::event_editor::on_google(conn, calendar_id)?;
    // Outlook lists the occurrences of a series beside it. An invitation
    // from mail that waits for an answer isn't in the calendar yet.
    let ids = conn
        .prepare(concat!(
            "SELECT id FROM calendar_events
             WHERE calendar_id IS ?1 AND deleted = 0
               AND COALESCE(status, '') <> 'CANCELLED'
               AND CASE WHEN calendar_id IS NULL AND is_local = 0
                        THEN COALESCE(rsvp_status, 'NEEDS-ACTION')
                        ELSE COALESCE(rsvp_status, '') END <> 'NEEDS-ACTION'
               AND NOT EXISTS(SELECT 1 FROM calendar_events series
                              WHERE series.calendar_id = calendar_events.calendar_id
                                AND series.caldav_href = calendar_events.series_master_id
                                AND series.rrule IS NOT NULL AND series.deleted = 0)
               AND ",
            shows_beside_outlook!(),
            " ORDER BY starts_at, id"
        ))?
        .query_map([calendar_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut events = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(row) = repo::calendar::sync_row_for(conn, id)? {
            events.push(build_put_body(&row, None));
        }
    }
    Ok(collection::write(
        events.iter().map(|event| (event.as_str(), on_google)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::parse_ics;
    use crate::db::repo::caldav::tests::add_connection;
    use crate::db::testutil;
    use crate::models::CalendarConnectionKind;

    const EXPORT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:planning@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
RRULE:FREQ=WEEKLY\r\nSUMMARY:Planning\r\nORGANIZER:mailto:boss@example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.com\r\n\
BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT1H\r\nATTENDEE:mailto:guest@example.com\r\n\
SUMMARY:Soon\r\nDESCRIPTION:Soon\r\nEND:VALARM\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:Soon\r\nEND:VALARM\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:planning@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
RECURRENCE-ID;TZID=Europe/Madrid:20261109T100000\r\n\
DTSTART;TZID=Europe/Madrid:20261109T120000\r\nDTEND;TZID=Europe/Madrid:20261109T130000\r\n\
SUMMARY:Planning\\, later\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:trip@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;VALUE=DATE:20270601\r\nDTEND;VALUE=DATE:20270604\r\nSUMMARY:Trip\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn uids_to_send(conn: &Connection) -> Vec<String> {
        let mut uids: Vec<String> = repo::calendar::dirty_rows(conn, 1)
            .unwrap()
            .into_iter()
            .map(|row| row.ical_uid)
            .collect();
        uids.sort();
        uids
    }

    fn count(conn: &Connection, table: &'static str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    fn many(count: usize) -> String {
        let events: String = (0..count)
            .map(|n| {
                format!(
                    "BEGIN:VEVENT\r\nUID:{n}@example.com\r\nDTSTART:20270601T090000Z\r\n\
                     SUMMARY:Event {n}\r\nEND:VEVENT\r\n"
                )
            })
            .collect();
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
    }

    fn calendar(conn: &Connection, kind: CalendarConnectionKind) -> i64 {
        let connection = add_connection(conn, 1, kind);
        repo::caldav::upsert_calendar(conn, &connection, "work", Some("Work"), None, false).unwrap()
    }

    /// Only the changed date of the series in the file.
    fn one_date() -> CalendarFile {
        let (from, _) = EXPORT.split_once("BEGIN:VEVENT").unwrap();
        let (_, changed) = EXPORT.split_once("END:VEVENT\r\n").unwrap();
        let (changed, _) = changed.split_once("BEGIN:VEVENT\r\nUID:trip").unwrap();
        let alone = collection::read(format!("{from}{changed}END:VCALENDAR\r\n").as_bytes());
        assert_eq!((alone.events.len(), alone.unreadable), (1, 0));
        alone
    }

    fn copy_of(conn: &Connection, uid: &str) -> String {
        conn.query_row(
            "SELECT ical_raw FROM calendar_events WHERE ical_uid = ?1",
            [uid],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn importing_a_file_twice_adds_nothing_the_second_time() {
        let mut conn = testutil::calendar_conn();
        let file = collection::read(EXPORT.as_bytes());

        assert_eq!(import(&mut conn, None, &file).unwrap().1.len(), 2);
        assert_eq!(import(&mut conn, None, &file).unwrap(), (0, vec![]));

        // Nobody is to hear of it: not the guests, not even by a reminder.
        let copy = copy_of(&conn, "planning@example.com");
        for left_out in ["boss@", "guest@", "ACTION:EMAIL"] {
            assert!(!copy.contains(left_out), "{copy}");
        }
        assert!(copy.contains("TRIGGER:-PT15M"));
        assert_eq!(
            parse_ics(&copy).len(),
            2,
            "the series and its moved occurrence"
        );
    }

    #[test]
    fn an_imported_event_goes_up_to_its_calendars_server() {
        let mut conn = testutil::calendar_conn();
        let connection = add_connection(&conn, 1, CalendarConnectionKind::Generic);
        let calendar = |name: &str, read_only| {
            let url = format!("https://dav.example.com/{name}/");
            repo::caldav::upsert_calendar(&conn, &connection, &url, Some(name), None, read_only)
                .unwrap()
        };
        let (work, shared) = (calendar("work", false), calendar("shared", true));
        let file = collection::read(EXPORT.as_bytes());

        let (account_id, added) = import(&mut conn, Some(work), &file).unwrap();
        assert_eq!((account_id, added.len()), (1, 2));
        assert!(import(&mut conn, Some(shared), &file).is_err());

        let queued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pending_actions
                 WHERE account_id = 1 AND kind = 'cal_put'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        // One action wakes the task, which goes by the events.
        assert_eq!(queued, 1);
        assert_eq!(
            uids_to_send(&conn),
            ["planning@example.com", "trip@example.com"]
        );
    }

    #[test]
    fn an_exported_calendar_parses_back_to_the_same_events() {
        let mut conn = testutil::calendar_conn();
        assert!(exported(&conn, None).unwrap().is_none());
        let file = collection::read(EXPORT.as_bytes());
        import(&mut conn, None, &file).unwrap();

        let exported = exported(&conn, None).unwrap().unwrap();

        assert_eq!(exported.matches("BEGIN:VTIMEZONE").count(), 1, "{exported}");
        let told = |file: &CalendarFile| {
            file.events
                .iter()
                .map(|(event, copy)| {
                    (
                        event.uid.clone(),
                        event.summary.clone(),
                        (event.starts_at_ms, event.ends_at_ms, event.all_day),
                        event.rrule.clone(),
                        parse_ics(copy).len(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(told(&collection::read(exported.as_bytes())), told(&file));
    }

    #[test]
    fn five_thousand_events_are_one_action_for_the_calendar_task() {
        let mut conn = testutil::calendar_conn();
        let work = calendar(&conn, CalendarConnectionKind::Generic);
        let file = collection::read(many(5_000).as_bytes());
        assert_eq!((file.events.len(), file.unreadable), (5_000, 0));

        let (account_id, added) = import(&mut conn, Some(work), &file).unwrap();
        assert_eq!((account_id, added.len()), (1, 5_000));
        assert_eq!(uids_to_send(&conn).len(), 5_000);
        assert_eq!(count(&conn, "pending_actions"), 1);

        assert_eq!(take_back(&mut conn, &added).unwrap(), [1]);
        assert_eq!(count(&conn, "pending_actions"), 2);
    }

    #[test]
    fn an_import_can_be_taken_back_and_made_again() {
        let mut conn = testutil::calendar_conn();
        let work = calendar(&conn, CalendarConnectionKind::Generic);
        let file = collection::read(EXPORT.as_bytes());
        let deleted = |conn: &Connection| -> Vec<bool> {
            conn.prepare("SELECT deleted FROM calendar_events ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };

        let (_, here) = import(&mut conn, None, &file).unwrap();
        assert_eq!(take_back(&mut conn, &here).unwrap(), [0]);
        assert_eq!(count(&conn, "calendar_events"), 0);
        assert_eq!(count(&conn, "pending_actions"), 0);

        // One is on the server already. Both wait for the task, as the other
        // may be on its way there.
        let (_, there) = import(&mut conn, Some(work), &file).unwrap();
        conn.execute(
            "UPDATE calendar_events SET caldav_href = 'a.ics', dirty = 0 WHERE id = ?1",
            [there[0]],
        )
        .unwrap();
        assert_eq!(take_back(&mut conn, &there).unwrap(), [1]);
        assert_eq!(deleted(&conn), [true, true]);

        // Before the server hears of it the same file brings them back.
        assert_eq!(import(&mut conn, Some(work), &file).unwrap(), (1, there));
        assert_eq!(deleted(&conn), [false, false]);
        assert_eq!(uids_to_send(&conn).len(), 2);
    }

    /// An import that adds something shows the calendar it goes to, no other.
    #[test]
    fn an_import_shows_its_calendar_again() {
        let mut conn = testutil::calendar_conn();
        let connection = add_connection(&conn, 1, CalendarConnectionKind::Generic);
        let calendar = |name: &str, read_only| {
            let url = format!("https://dav.example.com/{name}/");
            repo::caldav::upsert_calendar(&conn, &connection, &url, Some(name), None, read_only)
                .unwrap()
        };
        let (work, shared) = (calendar("work", false), calendar("shared", true));
        let hide = |conn: &Connection, id| {
            repo::caldav::set_calendar_in_view(conn, id, false).unwrap();
        };
        let hidden = |conn: &Connection| repo::caldav::calendars_out_of_view(conn).unwrap();
        for id in [Some(work), Some(shared), None] {
            hide(&conn, id);
        }
        let file = collection::read(EXPORT.as_bytes());

        assert!(import(&mut conn, Some(shared), &file).is_err());
        assert_eq!(hidden(&conn).len(), 3);
        import(&mut conn, Some(work), &file).unwrap();
        assert_eq!(hidden(&conn), HashSet::from([Some(shared), None]));

        // Nothing new comes in the second time.
        hide(&conn, Some(work));
        import(&mut conn, Some(work), &file).unwrap();
        assert_eq!(hidden(&conn).len(), 3);
        import(&mut conn, None, &file).unwrap();
        assert_eq!(hidden(&conn), HashSet::from([Some(work), Some(shared)]));
    }

    /// Outlook can't take the series, which stays on this device.
    #[test]
    fn an_import_shows_the_calendars_its_events_went_to() {
        let hidden_after = |file: &CalendarFile| {
            let mut conn = testutil::calendar_conn();
            let outlook = calendar(&conn, CalendarConnectionKind::Microsoft);
            for id in [Some(outlook), None] {
                repo::caldav::set_calendar_in_view(&conn, id, false).unwrap();
            }
            import(&mut conn, Some(outlook), file).unwrap();
            let hidden = repo::caldav::calendars_out_of_view(&conn).unwrap();
            (hidden, outlook)
        };
        let mut file = collection::read(EXPORT.as_bytes());
        assert_eq!(hidden_after(&file).0, HashSet::new());

        file.events
            .retain(|(event, _)| event.uid == "planning@example.com");
        let (hidden, outlook) = hidden_after(&file);
        assert_eq!(hidden, HashSet::from([Some(outlook)]));
    }

    /// Outlook takes no new series with changed dates.
    #[test]
    fn what_outlook_cannot_take_stays_on_this_device() {
        let mut conn = testutil::calendar_conn();
        let outlook = calendar(&conn, CalendarConnectionKind::Microsoft);
        let file = collection::read(EXPORT.as_bytes());

        let (_, added) = import(&mut conn, Some(outlook), &file).unwrap();
        assert_eq!(added.len(), 2);
        assert_eq!(uids_to_send(&conn), ["trip@example.com"]);
        let here: (i64, Option<i64>) = conn
            .query_row(
                "SELECT account_id, calendar_id FROM calendar_events WHERE ical_uid = ?1",
                ["planning@example.com"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(here, (0, None));
        assert!(
            import(&mut conn, Some(outlook), &file)
                .unwrap()
                .1
                .is_empty()
        );
    }

    /// Outlook gives a new event a UID of its own, and has a series as its
    /// occurrences.
    #[test]
    fn what_outlook_has_by_another_uid_is_not_added_again() {
        let mut conn = testutil::calendar_conn();
        let outlook = calendar(&conn, CalendarConnectionKind::Microsoft);
        let file = collection::read(EXPORT.as_bytes());
        let (trip, _) = file.events.iter().find(|(ev, _)| ev.all_day).unwrap();
        let trips = CalendarFile {
            events: vec![file.events[1].clone()],
            unreadable: 0,
        };
        let (_, added) = import(&mut conn, Some(outlook), &trips).unwrap();
        let first = copy_of(&conn, &trip.uid);
        assert!(first.contains("CREATED:"), "{first}");
        conn.execute(
            "UPDATE calendar_events SET caldav_href = 'graph-1', dirty = 0 WHERE id = ?1",
            [added[0]],
        )
        .unwrap();
        let mut theirs = trip.clone();
        theirs.uid = "040000008200E0@outlook".into();
        repo::calendar::upsert_remote(&conn, 1, outlook, "graph-1", "e", "", &theirs).unwrap();
        assert!(
            import(&mut conn, Some(outlook), &trips)
                .unwrap()
                .1
                .is_empty()
        );
        // Another at the same time, and one of that title at another, are new.
        for (title, days) in [("Fair", 0), ("Trip", 1)] {
            let mut other = trips.events[0].clone();
            other.0.uid = format!("{title}-{days}@example.com");
            other.0.summary = Some(title.into());
            other.0.starts_at_ms += days * 86_400_000;
            let other = CalendarFile {
                events: vec![other],
                unreadable: 0,
            };
            assert_eq!(
                import(&mut conn, Some(outlook), &other).unwrap().1.len(),
                1,
                "{title}"
            );
        }

        // The undo hasn't reached Outlook yet, so the import brings it back.
        take_back(&mut conn, &added).unwrap();
        assert_eq!(import(&mut conn, Some(outlook), &trips).unwrap().1, added);

        let mut occurrence = trip.clone();
        occurrence.uid = "graph-2".into();
        repo::calendar::upsert_remote(&conn, 1, outlook, "graph-2", "e", "", &occurrence).unwrap();
        repo::calendar::set_series_master(
            &conn,
            outlook,
            "graph-2",
            "master",
            "planning@example.com",
        )
        .unwrap();
        assert!(
            import(&mut conn, Some(outlook), &file)
                .unwrap()
                .1
                .is_empty()
        );
    }

    /// A file may have one date of a series alone, which shows in the series
    /// where the calendar has that.
    #[test]
    fn an_occurrence_of_a_series_that_is_there_is_not_added() {
        let whole = collection::read(EXPORT.as_bytes());
        let alone = one_date();
        for kind in [
            None,
            Some(CalendarConnectionKind::Generic),
            Some(CalendarConnectionKind::Microsoft),
        ] {
            let mut conn = testutil::calendar_conn();
            let work = kind.map(|kind| calendar(&conn, kind));
            assert_eq!(import(&mut conn, work, &alone).unwrap().1.len(), 1);
            assert!(import(&mut conn, work, &alone).unwrap().1.is_empty());

            let mut conn = testutil::calendar_conn();
            let work = kind.map(|kind| calendar(&conn, kind));
            if kind == Some(CalendarConnectionKind::Microsoft) {
                // Outlook has the series as its occurrences.
                let (trip, _) = &whole.events[1];
                let mut occurrence = trip.clone();
                occurrence.uid = "graph-1".into();
                let id = work.unwrap();
                repo::calendar::upsert_remote(&conn, 1, id, "graph-1", "e", "", &occurrence)
                    .unwrap();
                let series = "planning@example.com";
                repo::calendar::set_series_master(&conn, id, "graph-1", "master", series).unwrap();
            } else {
                import(&mut conn, work, &whole).unwrap();
            }
            assert!(import(&mut conn, work, &alone).unwrap().1.is_empty());
        }
    }

    /// The user's own calendars show what mail brought, and those of others
    /// don't.
    #[test]
    fn someone_elses_calendar_takes_events_known_from_mail() {
        let whole = collection::read(EXPORT.as_bytes());
        for (file, new) in [(whole, 2), (one_date(), 1)] {
            let mut conn = testutil::calendar_conn();
            let mine = calendar(&conn, CalendarConnectionKind::Generic);
            conn.execute_batch(
                "INSERT INTO calendar_connections
                     (id, account_id, kind, base_url, remote_account_id, owner_name)
                 VALUES (90, 1, 'jmap', 'https://jmap.example.com/', 'c', 'Alice');
                 INSERT INTO calendars (id, account_id, connection_id, url, shared_in)
                 VALUES (91, 1, 90, 'b', 1);
                 INSERT INTO calendar_events (account_id, message_id, ical_uid, starts_at)
                 VALUES (1, 1, 'planning@example.com', 0), (1, 2, 'trip@example.com', 0);",
            )
            .unwrap();
            assert!(import(&mut conn, Some(mine), &file).unwrap().1.is_empty());
            let (account_id, added) = import(&mut conn, Some(91), &file).unwrap();
            assert_eq!((account_id, added.len()), (1, new));
            assert!(import(&mut conn, Some(91), &file).unwrap().1.is_empty());
        }
    }

    /// The file's own reminders go up rather than the default ones, which an
    /// event without any gets as one made here does.
    #[test]
    fn an_imported_event_keeps_its_reminders() {
        let mut conn = testutil::calendar_conn();
        let work = calendar(&conn, CalendarConnectionKind::Generic);
        let two = EXPORT
            .replace("DTSTART;VALUE=DATE:20270601", "DTSTART:20270601T090000Z")
            .replace("DTEND;VALUE=DATE:20270604\r\n", "");
        import(&mut conn, Some(work), &collection::read(two.as_bytes())).unwrap();
        let routes = crate::caldav::route::pending(&conn, 1, &[30], &Default::default()).unwrap();
        let mut reminders: Vec<_> = routes
            .pushes
            .into_values()
            .flatten()
            .map(|push| (push.row.ical_uid, push.reminders))
            .collect();
        reminders.sort();
        assert_eq!(
            reminders,
            [
                ("planning@example.com".to_owned(), vec![]),
                ("trip@example.com".to_owned(), vec![30]),
            ]
        );
    }

    #[test]
    fn an_export_has_only_what_is_in_the_calendar() {
        let conn = testutil::calendar_conn();
        let work = calendar(&conn, CalendarConnectionKind::Generic);
        for (uid, calendar_id, is_local, status, answer) in [
            ("made-here", None, 1, None, None),
            ("cancelled", None, 1, Some("CANCELLED"), None),
            ("unanswered", None, 0, None, None),
            ("waiting", None, 0, None, Some("NEEDS-ACTION")),
            ("accepted", None, 0, None, Some("ACCEPTED")),
            ("from-the-server", Some(work), 0, None, None),
            ("invited-there", Some(work), 0, None, Some("NEEDS-ACTION")),
        ] {
            conn.execute(
                "INSERT INTO calendar_events
                    (account_id, calendar_id, ical_uid, starts_at, is_local, status, rsvp_status)
                 VALUES (1, ?1, ?2, 1000, ?3, ?4, ?5)",
                params![calendar_id, uid, is_local, status, answer],
            )
            .unwrap();
        }
        let uids = |calendar_id| {
            let file = exported(&conn, calendar_id).unwrap().unwrap();
            parse_ics(&file)
                .into_iter()
                .map(|event| event.uid)
                .collect::<Vec<_>>()
        };
        assert_eq!(uids(None), ["made-here", "accepted"]);
        assert_eq!(uids(Some(work)), ["from-the-server"]);
    }

    /// The invitation to the series of [`EXPORT`] as mail left it, once
    /// Outlook held the series.
    fn invitation_outlook_held(conn: &Connection) {
        conn.execute(
            "INSERT INTO calendar_events
                (account_id, message_id, ical_uid, starts_at, rrule, rsvp_status,
                 series_master_id)
             VALUES (1, 80, 'planning@example.com', 1000, 'FREQ=WEEKLY', 'ACCEPTED', 'master')",
            [],
        )
        .unwrap();
    }

    /// Outlook no longer has the series, so it shows nowhere, and importing
    /// it adds it.
    #[test]
    fn a_series_gone_from_outlook_can_be_imported() {
        let mut conn = testutil::calendar_conn();
        let outlook = calendar(&conn, CalendarConnectionKind::Microsoft);
        invitation_outlook_held(&conn);
        let (series, _) = EXPORT.split_once("END:VEVENT\r\n").unwrap();
        let series = format!("{series}END:VEVENT\r\nEND:VCALENDAR\r\n");
        let file = collection::read(series.as_bytes());
        assert_eq!(import(&mut conn, Some(outlook), &file).unwrap().1.len(), 1);
        assert!(
            import(&mut conn, Some(outlook), &file)
                .unwrap()
                .1
                .is_empty()
        );
    }

    #[test]
    fn an_occurrence_of_a_series_gone_from_outlook_can_be_imported() {
        let mut conn = testutil::calendar_conn();
        let outlook = calendar(&conn, CalendarConnectionKind::Microsoft);
        invitation_outlook_held(&conn);
        let (from, _) = EXPORT.split_once("BEGIN:VEVENT").unwrap();
        let (_, changed) = EXPORT.split_once("END:VEVENT\r\n").unwrap();
        let (changed, _) = changed.split_once("BEGIN:VEVENT\r\nUID:trip").unwrap();
        let file = collection::read(format!("{from}{changed}END:VCALENDAR\r\n").as_bytes());
        assert_eq!(import(&mut conn, Some(outlook), &file).unwrap().1.len(), 1);
    }

    /// What shows from Outlook alone isn't among the events on this device.
    #[test]
    fn an_export_leaves_out_an_invitation_that_shows_from_outlook() {
        let conn = testutil::calendar_conn();
        invitation_outlook_held(&conn);
        let file = exported(&conn, None).unwrap().unwrap();
        assert!(file.contains("UID:planning@example.com"), "{file}");
        calendar(&conn, CalendarConnectionKind::Microsoft);
        assert_eq!(exported(&conn, None).unwrap(), None);
    }
}
