//! Calendar files (.ics): taking in the events of one, as another program
//! exported them, and writing the events of a calendar to one.

use rusqlite::{Connection, params};

use crate::Core;
use crate::caldav::push::build_put_body;
use crate::calendar::collection::{self, CalendarFile};
use crate::calendar::combined;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;

pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

impl Core {
    /// Add the events of a calendar file to a calendar, or without one to
    /// this device. Those the calendar has already stay as they are, and
    /// guests are left out, so that no server invites them. Returns how many
    /// were added.
    pub async fn import_events(&self, file: Vec<u8>, calendar_id: Option<i64>) -> Result<usize> {
        if file.len() > MAX_FILE_BYTES {
            return Err(CoreError::Other("the file is larger than 32 MB".into()));
        }
        let text = String::from_utf8(file)
            .map_err(|_| CoreError::Other("the file isn't text in UTF-8".into()))?;
        let file = tokio::task::spawn_blocking(move || collection::read(&text))
            .await
            .map_err(|error| CoreError::Other(error.to_string()))??;
        let (account_id, added) = self
            .calendar_db
            .write(move |conn| import(conn, calendar_id, &file))
            .await?;
        self.nudge_cal(Some(account_id)).await;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(added)
    }

    /// A calendar as a file, or without one the events that are on this
    /// device only. None when it has no events.
    pub async fn export_events(&self, calendar_id: Option<i64>) -> Result<Option<String>> {
        self.calendar_db
            .read(move |conn| exported(conn, calendar_id))
            .await
    }
}

/// The account the events went to, and how many are new there.
fn import(
    conn: &mut Connection,
    calendar_id: Option<i64>,
    file: &CalendarFile,
) -> Result<(i64, usize)> {
    let tx = conn.transaction()?;
    let account_id = match calendar_id {
        None => 0,
        Some(id) => {
            repo::caldav::get_calendar(&tx, id)?
                .filter(|calendar| calendar.enabled && !calendar.read_only)
                .ok_or_else(|| CoreError::NotFound("calendar".into()))?
                .account_id
        }
    };
    let mut added = 0;
    for (event, copy) in &file.events {
        // An event known from mail counts, but not one the user removed,
        // which only a mark is left of.
        let known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM calendar_events
                           WHERE account_id = ?1 AND ical_uid = ?2
                             AND (calendar_id = ?3 OR (calendar_id IS NULL AND deleted = 0)))",
            params![account_id, event.uid, calendar_id],
            |row| row.get(0),
        )?;
        if known {
            continue;
        }
        tx.execute(
            "INSERT INTO calendar_events
                (account_id, calendar_id, ical_uid, ical_raw, summary, location, description,
                 join_url, url, sequence, rrule, tzid, starts_at, ends_at, all_day, status,
                 is_local)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1)",
            params![
                account_id,
                calendar_id,
                event.uid,
                collection::without_people(copy),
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
            ],
        )?;
        Core::queue_cal_push(&tx, tx.last_insert_rowid(), account_id, "cal_put", false)?;
        added += 1;
    }
    tx.commit()?;
    Ok((account_id, added))
}

fn exported(conn: &Connection, calendar_id: Option<i64>) -> Result<Option<String>> {
    // Outlook lists the occurrences of a series beside it.
    let ids = conn
        .prepare(
            "SELECT id FROM calendar_events event
             WHERE calendar_id IS ?1 AND deleted = 0
               AND NOT EXISTS(SELECT 1 FROM calendar_events series
                              WHERE series.calendar_id = event.calendar_id
                                AND series.caldav_href = event.series_master_id
                                AND series.rrule IS NOT NULL AND series.deleted = 0)
             ORDER BY starts_at, id",
        )?
        .query_map([calendar_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut events = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(row) = repo::calendar::sync_row_for(conn, id)? {
            events.push(build_put_body(&row, None));
        }
    }
    Ok(combined(events.iter().map(String::as_str)))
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
        let file = collection::read(EXPORT).unwrap();

        assert_eq!(import(&mut conn, None, &file).unwrap(), (0, 2));
        assert_eq!(import(&mut conn, None, &file).unwrap(), (0, 0));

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
        let file = collection::read(EXPORT).unwrap();

        assert_eq!(import(&mut conn, Some(work), &file).unwrap(), (1, 2));
        assert!(import(&mut conn, Some(shared), &file).is_err());

        let queued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pending_actions
                 WHERE account_id = 1 AND kind = 'cal_put'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(queued, 2);
    }

    #[test]
    fn an_exported_calendar_parses_back_to_the_same_events() {
        let mut conn = testutil::calendar_conn();
        assert!(exported(&conn, None).unwrap().is_none());
        let file = collection::read(EXPORT).unwrap();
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
        assert_eq!(told(&collection::read(&exported).unwrap()), told(&file));
    }
}
