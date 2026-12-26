//! The occurrences that a calendar on Exchange has without their series,
//! each a row of its own by its own id (see
//! [`crate::calendar::lone_occurrence`]). Their `series_uid` is the UID of
//! the series, but they have no series master, unlike the occurrences an
//! Outlook calendar lists of a series it has ([`super::set_series_master`]).
//!
//! Mail names such an occurrence by that UID and by when the series has it
//! start (RECURRENCE-ID), which finds its row.

use rusqlite::{Connection, params};

use super::{
    CalendarVersion, Invitation, SyncRow, may_change, message_calendar, upsert_remote,
    version_of_row,
};
use crate::calendar::lone_occurrence::{self, Kept, Named};
use crate::calendar::{IcsEvent, parse_ics};
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;

/// The row of such an occurrence.
struct Held {
    id: i64,
    /// The calendar no longer has it. The row is left so that its mail
    /// doesn't bring it back.
    deleted: bool,
    kept: Kept,
}

/// The occurrences of the series `uid` that the calendar has, or had,
/// without it.
fn of_series(conn: &Connection, account_id: i64, uid: &str) -> Result<Vec<Held>> {
    let mut statement = conn.prepare(
        "SELECT id, deleted, ical_uid, COALESCE(ical_raw, '')
         FROM calendar_events
         WHERE account_id = ?1 AND series_uid = ?2 AND series_master_id IS NULL
         ORDER BY message_id IS NULL, id",
    )?;
    let rows = statement
        .query_map(params![account_id, uid], |row| {
            let (id, calendar): (String, String) = (row.get(2)?, row.get(3)?);
            let Some(kept) = Kept::of(&id, &calendar) else {
                return Ok(None);
            };
            Ok(Some(Held {
                id: row.get(0)?,
                deleted: row.get::<_, i64>(1)? != 0,
                kept,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().flatten().collect())
}

/// The one of `rows` that a message names `named`, one the calendar still
/// has before one it had.
fn find(rows: &[Held], named: Named) -> Option<&Held> {
    rows.iter()
        .filter_map(|row| Some((row.deleted, row.kept.same(named)?, row)))
        .min_by_key(|(deleted, same, _)| (*deleted, *same))
        .map(|(_, _, row)| row)
}

/// The calendar's version of the occurrence that a message names `named`, of
/// the series `uid`, if the calendar has it without the series, or had it.
pub(crate) fn version(
    conn: &Connection,
    account_id: i64,
    uid: &str,
    named: Named,
) -> Result<Option<CalendarVersion>> {
    match find(&of_series(conn, account_id, uid)?, named) {
        Some(row) => version_of_row(conn, row.id),
        None => Ok(None),
    }
}

/// Have the occurrences that `invitation` is about, and that the calendar
/// has without their series, name its message as the last about them, unless
/// it is older than theirs. What they say is for their server to change.
///
/// Whether the calendar has the one the message is answered for, or had it.
pub(super) fn link(conn: &Connection, invitation: &Invitation, own: &OwnAddresses) -> Result<bool> {
    let rows = of_series(conn, invitation.account_id, invitation.uid)?;
    let row_of = |version| Named::of(version).and_then(|named| find(&rows, named));
    for &version in invitation.versions {
        let Some(row) = row_of(version) else {
            continue;
        };
        if !row.deleted && may_change(conn, row.id, invitation.originator, own)? {
            // One message names one row of an event in the account, and
            // another calendar may have a copy that does already.
            conn.execute(
                "UPDATE OR IGNORE calendar_events
                 SET message_id = ?2, dtstamp = COALESCE(?4, dtstamp)
                 WHERE id = ?1
                   AND (?3 > sequence
                        OR (?3 = sequence
                            AND (?4 IS NULL OR dtstamp IS NULL OR ?4 >= dtstamp)))",
                params![
                    row.id,
                    invitation.message_id,
                    version.sequence,
                    version.dtstamp_ms,
                ],
            )?;
        }
    }
    let answered = lone_occurrence::about(invitation.versions.iter().copied(), invitation.uid);
    Ok(answered.and_then(row_of).is_some())
}

/// Store the occurrence `ev` of a calendar that has it without its series,
/// as [`upsert_remote`] stores an event: its UID is its own id. An
/// invitation to it from mail, which goes by the UID of the series, becomes
/// the calendar's, with the user's answer.
pub(crate) fn upsert(
    conn: &Connection,
    account_id: i64,
    calendar_id: i64,
    href: &str,
    etag: &str,
    ical_raw: &str,
    ev: &IcsEvent,
) -> Result<bool> {
    let Some((series, _)) = lone_occurrence::parts(&ev.uid) else {
        return upsert_remote(conn, account_id, calendar_id, href, etag, ical_raw, ev);
    };
    let stored = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM calendar_events
                        WHERE (calendar_id = ?1 AND caldav_href = ?2)
                           OR (account_id = ?3 AND ical_uid = ?4))",
        params![calendar_id, href, account_id, ev.uid],
        |row| row.get::<_, bool>(0),
    )?;
    if !stored
        && let Some(kept) = Kept::of(&ev.uid, ical_raw)
        && let Some(id) = invitation_to(conn, account_id, series, &kept)?
    {
        conn.execute(
            "UPDATE calendar_events SET ical_uid = ?2 WHERE id = ?1",
            params![id, ev.uid],
        )?;
    }
    let inserted = upsert_remote(conn, account_id, calendar_id, href, etag, ical_raw, ev)?;
    conn.execute(
        "UPDATE calendar_events SET series_uid = ?3 WHERE calendar_id = ?1 AND caldav_href = ?2",
        params![calendar_id, href, series],
    )?;
    Ok(inserted)
}

/// The row that an invitation to the occurrence `kept` of `series` alone
/// left, which is in no calendar yet. Its message may be gone since.
fn invitation_to(
    conn: &Connection,
    account_id: i64,
    series: &str,
    kept: &Kept,
) -> Result<Option<i64>> {
    let mut statement = conn.prepare(
        "SELECT id, ical_raw FROM calendar_events
         WHERE account_id = ?1 AND ical_uid = ?2 AND calendar_id IS NULL
           AND dirty = 0 AND ical_raw IS NOT NULL
         ORDER BY message_id IS NULL, id",
    )?;
    let mut rows = statement.query(params![account_id, series])?;
    while let Some(row) = rows.next()? {
        let events = parse_ics(&row.get::<_, String>(1)?);
        // The occurrence that an answer to it is about.
        let invited = lone_occurrence::about(&events, series).and_then(Named::of);
        if invited.is_some_and(|invited| kept.same(invited).is_some()) {
            return Ok(Some(row.get(0)?));
        }
    }
    Ok(None)
}

/// The event of `row` as its organizer knows it, and when the series has it
/// start, when it is an occurrence that the calendar has without its series.
/// An answer names it so. Its text is the calendar's, but for its
/// RECURRENCE-ID, which is as the message `answered` writes it, or else the
/// last about it.
pub(crate) fn as_invited(
    conn: &Connection,
    row: &SyncRow,
    answered: Option<i64>,
) -> Result<Option<(SyncRow, i64)>> {
    let alone = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM calendar_events
                        WHERE id = ?1 AND series_uid IS NOT NULL
                          AND series_master_id IS NULL)",
        params![row.event.id],
        |row| row.get::<_, bool>(0),
    )?;
    let Some(calendar) = row.ical_raw.as_deref().filter(|_| alone) else {
        return Ok(None);
    };
    let mut invitations = Vec::new();
    for message_id in [answered, row.event.message_id].into_iter().flatten() {
        invitations.extend(message_calendar(conn, message_id)?);
    }
    let Some(text) = lone_occurrence::as_invited(calendar, &row.ical_uid, &invitations) else {
        return Ok(None);
    };
    let Some((uid, original)) = parse_ics(&text)
        .into_iter()
        .find_map(|event| Some((event.uid, event.recurrence_id_ms?)))
    else {
        return Ok(None);
    };
    let mut invited = row.clone();
    invited.ical_uid = uid;
    invited.ical_raw = Some(text);
    invited.event.message_id = row.event.message_id.or(answered);
    Ok(Some((invited, original)))
}

#[cfg(test)]
mod tests {
    use super::super::{
        NewEvents, Originator, apply_invitation, delete_by_href, keep_message_calendar,
        meeting_rows, set_series_master, sync_row_for, version_about,
    };
    use super::*;
    use crate::db::testutil;

    const SERIES: &str = "weekly@test";

    fn at(utc: &str) -> i64 {
        crate::calendar::parse_dt(utc).unwrap().0
    }

    /// A store with two calendars on Exchange, 1 and 2.
    fn exchange() -> Connection {
        let c = testutil::calendar_conn();
        c.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'exchange', 'https://mail.example.test/')",
            [],
        )
        .unwrap();
        for id in [1, 2] {
            c.execute(
                "INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (?1, 1, 1, 'folder-' || ?1)",
                [id],
            )
            .unwrap();
        }
        c
    }

    /// Store the item `href` of `calendar`: the occurrence that the series
    /// has on `day` in November 2026, there at `original` as far as Exchange
    /// knows, on the clock it now starts on at `start`, both as iCalendar has
    /// them after the name of the property.
    fn item(c: &Connection, calendar: i64, href: &str, day: u32, original: &str, start: &str) {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let raw = lone_occurrence::own(
            &format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{SERIES}\r\nRECURRENCE-ID{original}\r\n\
                 SEQUENCE:1\r\nDTSTART{start}\r\nDURATION:PT1H\r\nSUMMARY:Weekly\r\n\
                 ORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            ),
            &lone_occurrence::id(SERIES, day),
        );
        let ev = parse_ics(&raw).remove(0);
        upsert(c, 1, calendar, href, "k1", &raw, &ev).unwrap();
    }

    /// Store the item `href` of `calendar`: the occurrence on `day` at 10:00
    /// in Berlin, where the series has it too.
    fn at_ten(c: &Connection, calendar: i64, href: &str, day: u32) {
        let ten = format!(";TZID=Europe/Berlin:202611{day}T100000");
        item(c, calendar, href, day, &ten, &ten);
    }

    /// The invitation to the occurrence that the series has start at
    /// `original` alone, there at `start`, written on the `written`th of
    /// November.
    fn invitation(sequence: i64, original: &str, start: &str, written: u32) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:{SERIES}\r\n\
             RECURRENCE-ID{original}\r\nSEQUENCE:{sequence}\r\nDTSTAMP:202611{written:02}T080000Z\r\n\
             DTSTART{start}\r\nDURATION:PT1H\r\nSUMMARY:Weekly\r\nORGANIZER:mailto:alice@test.dev\r\n\
             ATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    /// Read `calendar` from the mail `message_id` of `from`.
    fn read(c: &Connection, message_id: i64, from: &str, calendar: &str) {
        let mut own = OwnAddresses::default();
        own.insert("me@test.dev".into());
        let originator = Originator {
            email: from,
            trusted: true,
        };
        keep_message_calendar(c, 1, message_id, calendar).unwrap();
        apply_invitation(c, 1, message_id, calendar, &own, NewEvents::Add, originator).unwrap();
    }

    /// Each event: its item, its mail and whether it is off the calendar.
    fn events(c: &Connection) -> Vec<(Option<String>, Option<i64>, bool)> {
        c.prepare("SELECT caldav_href, message_id, deleted FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? != 0))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn row_of(c: &Connection, href: &str) -> SyncRow {
        let id = c
            .query_row(
                "SELECT id FROM calendar_events WHERE caldav_href = ?1",
                [href],
                |row| row.get(0),
            )
            .unwrap();
        sync_row_for(c, id).unwrap().unwrap()
    }

    #[test]
    fn mail_and_the_calendar_meet_in_the_occurrence_they_mean() {
        let ten = ";TZID=Europe/Berlin:20261116T100000";
        let date = ";VALUE=DATE:20261116";
        // When the series has it start and when it starts now, by the item of
        // the 16th and by its mail.
        for (original, start, mail_original, mail_start, same) in [
            // Both know when the series has it, however it was moved since.
            (
                ten,
                ";TZID=Europe/Berlin:20261118T140000",
                ":20261116T090000Z",
                ":20261116T090000Z",
                true,
            ),
            // Exchange knows the day alone, and has it moved since.
            (
                ";TZID=Europe/Berlin:20261116T140000",
                ";TZID=Europe/Berlin:20261119T140000",
                ten,
                ten,
                true,
            ),
            // One that lasts whole days, for the calendar, for the mail, or
            // for both.
            (date, date, ten, ten, true),
            (";TZID=Europe/Berlin:20261116T000000", ten, date, ten, true),
            (date, date, date, date, true),
            // One that Outlook has last from midnight to midnight.
            (
                date,
                date,
                ";TZID=Europe/Berlin:20261116T000000",
                ";TZID=Europe/Berlin:20261116T000000",
                true,
            ),
            // The next one.
            (
                ten,
                ten,
                ";TZID=Europe/Berlin:20261117T100000",
                ";TZID=Europe/Berlin:20261117T100000",
                false,
            ),
            // The one before, at 16:00 in Los Angeles, which in UTC is on
            // the 16th.
            (
                ";TZID=America/Los_Angeles:20261116T160000",
                ";TZID=America/Los_Angeles:20261116T160000",
                ":20261116T000000Z",
                ":20261116T000000Z",
                false,
            ),
            (
                date,
                date,
                ";VALUE=DATE:20261117",
                ";VALUE=DATE:20261117",
                false,
            ),
        ] {
            let invitation = invitation(1, mail_original, mail_start, 2);
            let expected = if same {
                vec![(Some("a".to_owned()), Some(70), false)]
            } else {
                vec![(None, Some(70), false), (Some("a".to_owned()), None, false)]
            };

            let c = exchange();
            read(&c, 70, "alice@test.dev", &invitation);
            item(&c, 1, "a", 16, original, start);
            assert_eq!(events(&c), expected, "mail first, {original} {start}");

            let c = exchange();
            item(&c, 1, "a", 16, original, start);
            read(&c, 70, "alice@test.dev", &invitation);
            let mut found = events(&c);
            found.sort();
            assert_eq!(found, expected, "calendar first, {original} {start}");
        }
    }

    #[test]
    fn an_invitation_joins_the_calendar_without_its_mail() {
        let c = exchange();
        let nine = ":20261116T090000Z";
        read(&c, 70, "alice@test.dev", &invitation(1, nine, nine, 2));
        c.execute(
            "UPDATE calendar_events SET message_id = NULL, rsvp_status = 'ACCEPTED'",
            [],
        )
        .unwrap();
        at_ten(&c, 1, "b", 23);
        at_ten(&c, 1, "a", 16);
        assert_eq!(
            events(&c),
            [
                (Some("a".into()), None, false),
                (Some("b".into()), None, false)
            ]
        );
        let answer = row_of(&c, "a").event.rsvp_status;
        assert_eq!(answer.as_deref(), Some("ACCEPTED"));
    }

    #[test]
    fn an_invitation_joins_the_calendar_from_beside_another_event() {
        let c = exchange();
        let nine = ":20261116T090000Z";
        let another = "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:another@test\r\n\
                       DTSTAMP:20261102T080000Z\r\nDTSTART:20261120T090000Z\r\n\
                       ORGANIZER:mailto:alice@test.dev\r\nATTENDEE:mailto:me@test.dev\r\n\
                       END:VEVENT\r\nEND:VCALENDAR\r\n";
        let mail = invitation(1, nine, nine, 2);
        let mail = mail.replace("END:VEVENT\r\nEND:VCALENDAR\r\n", another);
        read(&c, 70, "alice@test.dev", &mail);
        at_ten(&c, 1, "a", 16);
        let mut found = events(&c);
        found.sort();
        assert_eq!(
            found,
            [(None, Some(70), false), (Some("a".into()), Some(70), false)]
        );
    }

    #[test]
    fn a_mail_is_answered_for_its_first_occurrence_also_when_another_is_known() {
        let on = |day: u32| {
            let nine = format!(":202611{day}T090000Z");
            invitation(1, &nine, &nine, 2)
        };
        let (first, later) = (on(16), on(23));
        let event = &later[later.find("BEGIN:VEVENT").unwrap()..];
        let both = first.replace("END:VCALENDAR\r\n", event);
        assert_eq!(parse_ics(&both).len(), 2);
        let named = Named::of(&parse_ics(&first)[0]);

        let c = exchange();
        at_ten(&c, 1, "b", 23);
        read(&c, 70, "alice@test.dev", &both);
        assert_eq!(
            events(&c),
            [(Some("b".into()), Some(70), false), (None, Some(70), false)]
        );
        let shown = version_about(&c, 1, SERIES, named).unwrap().unwrap();
        assert_eq!(shown.event.starts_at, at("20261116T090000Z"));

        // It becomes the calendar's once that has it too.
        at_ten(&c, 1, "a", 16);
        assert_eq!(
            events(&c),
            [
                (Some("b".into()), Some(70), false),
                (Some("a".into()), Some(70), false)
            ]
        );
    }

    #[test]
    fn several_occurrences_of_one_series_keep_apart() {
        let c = exchange();
        let first = invitation(1, ":20261116T090000Z", ":20261116T090000Z", 2);
        read(&c, 70, "alice@test.dev", &first);
        c.execute("UPDATE calendar_events SET rsvp_status = 'ACCEPTED'", [])
            .unwrap();
        at_ten(&c, 1, "b", 23);
        at_ten(&c, 1, "a", 16);
        let (a, b) = (row_of(&c, "a"), row_of(&c, "b"));
        assert_eq!(a.event.rsvp_status.as_deref(), Some("ACCEPTED"));
        assert_eq!(b.event.rsvp_status, None);
        assert_eq!(a.ical_uid, "weekly@test/20261116");
        let mut meeting = meeting_rows(&c, 1, SERIES).unwrap();
        meeting.sort_unstable();
        assert_eq!(
            meeting,
            [a.event.id, b.event.id],
            "one meeting, so neither clashes with the other"
        );
        // Each stays the one it is as it moves, also when it isn't said when
        // the series has it.
        for (day, href) in [(23, "b"), (16, "a")] {
            let noon = ";TZID=Europe/Berlin:20261118T120000";
            let original = format!(";TZID=Europe/Berlin:202611{day}T120000");
            item(&c, 1, href, day, &original, noon);
        }
        assert_eq!(
            events(&c),
            [
                (Some("a".into()), Some(70), false),
                (Some("b".into()), None, false)
            ]
        );
    }

    #[test]
    fn only_the_organizers_newest_mail_is_linked() {
        let c = exchange();
        at_ten(&c, 1, "a", 16);
        let version = |sequence, written| {
            invitation(sequence, ":20261116T090000Z", ":20261116T110000Z", written)
        };
        let linked = || events(&c)[0].1;
        read(&c, 70, "mallory@test.dev", &version(1, 3));
        assert_eq!(linked(), None);
        read(&c, 71, "alice@test.dev", &version(1, 3));
        read(&c, 72, "alice@test.dev", &version(0, 4));
        read(&c, 73, "alice@test.dev", &version(1, 2));
        assert_eq!(linked(), Some(71), "older versions");
        read(&c, 74, "alice@test.dev", &version(1, 3));
        assert_eq!(linked(), Some(74), "the same version again");
        read(&c, 75, "alice@test.dev", &version(2, 5));
        assert_eq!(linked(), Some(75));
        assert_eq!(
            row_of(&c, "a").event.starts_at,
            at("20261116T090000Z"),
            "its server says when it is"
        );
    }

    #[test]
    fn one_taken_off_the_calendar_stays_off_until_it_is_back_there() {
        let c = exchange();
        let mail = invitation(1, ":20261116T090000Z", ":20261116T090000Z", 2);
        at_ten(&c, 1, "a", 16);
        read(&c, 70, "alice@test.dev", &mail);
        delete_by_href(&c, 1, "a").unwrap();
        read(&c, 70, "alice@test.dev", &mail);
        assert_eq!(events(&c), [(None, Some(70), true)]);
        let named = Named::of(&parse_ics(&mail)[0]).unwrap();
        let version = version(&c, 1, SERIES, named).unwrap().unwrap();
        assert!(version.deleted);

        at_ten(&c, 1, "a2", 16);
        assert_eq!(events(&c), [(Some("a2".into()), Some(70), false)]);
    }

    #[test]
    fn a_copy_in_another_calendar_is_an_event_of_its_own() {
        let c = exchange();
        at_ten(&c, 1, "a", 16);
        let mail = invitation(1, ":20261116T090000Z", ":20261116T090000Z", 2);
        read(&c, 70, "alice@test.dev", &mail);
        at_ten(&c, 2, "b", 16);
        read(&c, 71, "alice@test.dev", &mail);
        assert_eq!(
            events(&c),
            [
                (Some("a".into()), Some(71), false),
                (Some("b".into()), None, false)
            ]
        );
    }

    #[test]
    fn an_answer_names_the_occurrence_as_the_organizer_does() {
        let c = exchange();
        // Exchange knows the day alone, and has it at 14:00.
        let two = ";TZID=Europe/Berlin:20261116T140000";
        item(&c, 1, "a", 16, two, two);
        let row = row_of(&c, "a");
        let invited = |row: &SyncRow, answered| {
            let (invited, original) = as_invited(&c, row, answered).unwrap().unwrap();
            assert_eq!(invited.ical_uid, SERIES);
            let raw = invited.ical_raw.unwrap();
            assert_eq!(parse_ics(&raw)[0].recurrence_id_ms, Some(original));
            // The calendar has the rest.
            for line in ["UID:weekly@test", &format!("DTSTART{two}"), "SEQUENCE:1"] {
                assert!(raw.contains(&format!("\r\n{line}\r\n")), "{line} in {raw}");
            }
            (original, invited.event.message_id)
        };
        assert_eq!(invited(&row, None), (at("20261116T130000Z"), None));

        // The mail answered says when the series has it, although nothing
        // confirms who sent it.
        let mail = |hour| {
            let original = format!(":20261116T{hour}0000Z");
            invitation(0, &original, ":20261116T130000Z", 2)
        };
        read(&c, 70, "mallory@test.dev", &mail("09"));
        assert_eq!(row_of(&c, "a").event.message_id, None);
        let (nine, eight) = (at("20261116T090000Z"), at("20261116T080000Z"));
        assert_eq!(invited(&row, Some(70)), (nine, Some(70)));

        // Else the last one about it does.
        keep_message_calendar(&c, 1, 71, &mail("08")).unwrap();
        let mut linked = row;
        linked.event.message_id = Some(71);
        assert_eq!(invited(&linked, None), (eight, Some(71)));
        assert_eq!(invited(&linked, Some(70)), (nine, Some(71)));
    }

    #[test]
    fn other_events_go_by_their_own_names() {
        let c = exchange();
        // One that only looks like it, and an occurrence of a series that
        // an Outlook calendar has.
        for (href, day) in [("x", 16), ("y", 23)] {
            let ev = IcsEvent {
                uid: format!("{SERIES}/202611{day}"),
                starts_at_ms: at("20261116T090000Z"),
                ..Default::default()
            };
            upsert_remote(&c, 1, 1, href, "k1", "", &ev).unwrap();
        }
        set_series_master(&c, 1, "y", "master-1", SERIES).unwrap();
        for href in ["x", "y"] {
            assert!(as_invited(&c, &row_of(&c, href), None).unwrap().is_none());
        }
        assert!(of_series(&c, 1, SERIES).unwrap().is_empty());
    }
}
