use chrono::TimeZone;

use super::*;
use crate::caldav::task::{OCCURRENCE_KIND, OccurrenceChange, QueuedOccurrence};
use crate::calendar::parse_ics;
use crate::config::Paths;
use crate::db::repo::calendar::upsert_remote;

const HOUR: i64 = 3_600_000;

const MADRID: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\n\
    BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nDTSTART:19700329T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
    BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nDTSTART:19701025T030000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";

/// A planning meeting every week at 10:00 in Madrid, five times from
/// November 2, 2026, with `more` lines in the series and `rest` after it,
/// such as occurrences changed on their own.
fn planning(more: &str, rest: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{MADRID}BEGIN:VEVENT\r\nUID:planning@test\r\n\
         SEQUENCE:1\r\nDTSTART;TZID=Europe/Madrid:20261102T100000\r\n\
         DTEND;TZID=Europe/Madrid:20261102T110000\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\n\
         SUMMARY:Planning\r\nLOCATION:Room 1\r\n{more}END:VEVENT\r\n{rest}END:VCALENDAR\r\n"
    )
}

/// November 2026, in UTC, an hour behind Madrid then.
fn at(day: u32, hour: u32, minute: u32) -> i64 {
    chrono::Utc
        .with_ymd_and_hms(2026, 11, day, hour, minute, 0)
        .unwrap()
        .timestamp_millis()
}

async fn core() -> (tempfile::TempDir, Core) {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                 VALUES (1, 1, 'generic', 'https://dav.test/');
                 INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (1, 1, 1, 'https://dav.test/cal/');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (tmp, core)
}

/// An event made here that a calendar server keeps at `href`, as `raw`.
async fn made_here(core: &Core, href: &str, raw: String) -> i64 {
    let href = href.to_owned();
    core.calendar_db
        .write(move |conn| {
            let series = parse_ics(&raw).remove(0);
            upsert_remote(conn, 1, 1, &href, "\"v1\"", &raw, &series)?;
            conn.execute(
                "UPDATE calendar_events SET is_local = 1 WHERE caldav_href = ?1",
                [&href],
            )?;
            Ok(conn.query_row(
                "SELECT id FROM calendar_events WHERE caldav_href = ?1",
                [&href],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// The occurrences of event `id` in November, as shown: when each starts
/// and ends, its title, and which it is (its RECURRENCE-ID).
async fn shown(core: &Core, id: i64) -> Vec<(i64, i64, String, i64)> {
    core.list_events(at(1, 0, 0), at(30, 23, 0))
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.id == id)
        .map(|event| {
            (
                event.starts_at,
                event.ends_at.unwrap(),
                event.summary.unwrap_or_default(),
                event.recurrence_id.unwrap_or_default(),
            )
        })
        .collect()
}

fn occurrence(start: i64, end: i64, title: &str, original: i64) -> (i64, i64, String, i64) {
    (start, end, title.to_owned(), original)
}

/// The changes to occurrences queued for servers, with what became of each.
async fn queued(core: &Core) -> Vec<(QueuedOccurrence, String)> {
    core.calendar_db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT payload, state FROM pending_actions WHERE kind = ?1 ORDER BY id",
            )?;
            let rows = statement
                .query_map([OCCURRENCE_KIND], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .map(|(payload, state)| (serde_json::from_str(&payload).unwrap(), state))
                .collect())
        })
        .await
        .unwrap()
}

/// The edits of whole events queued for servers.
async fn queued_edits(core: &Core) -> i64 {
    core.calendar_db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE kind = 'cal_put'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

async fn row(core: &Core, id: i64) -> repo::calendar::SyncRow {
    core.calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, id))
        .await
        .unwrap()
        .unwrap()
}

/// The edit of the occurrence `original` of the planning meeting to read
/// `title` from `start` to `end`.
fn planning_edit(id: i64, original: i64, title: &str, start: i64, end: i64) -> UpdateEventArgs {
    UpdateEventArgs {
        event_id: id,
        summary: title.into(),
        description: None,
        location: Some("Room 1".into()),
        join_url: None,
        starts_at: start,
        ends_at: Some(end),
        all_day: false,
        attendees: Vec::new(),
        notify: false,
        occurrence: Some(original),
        series: false,
    }
}

#[tokio::test]
async fn one_occurrence_changes_on_its_own_here_then_on_its_server() {
    let (_tmp, core) = core().await;
    let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
    let second = at(9, 9, 0);
    let edit = planning_edit(id, second, "Planning (long)", at(9, 10, 30), at(9, 12, 0));
    core.update_event(edit.clone()).await.unwrap();
    let shown_now = shown(&core, id).await;
    assert_eq!(
        shown_now[..3],
        [
            occurrence(at(2, 9, 0), at(2, 10, 0), "Planning", at(2, 9, 0)),
            occurrence(at(9, 10, 30), at(9, 12, 0), "Planning (long)", second),
            occurrence(at(16, 9, 0), at(16, 10, 0), "Planning", at(16, 9, 0)),
        ]
    );
    // The series stays as it was, with no edit of its own to go up.
    let series = row(&core, id).await;
    assert_eq!(
        (series.event.summary.as_deref(), series.event.starts_at),
        (Some("Planning"), at(2, 9, 0))
    );
    assert_eq!(queued_edits(&core).await, 0);
    let [(change, state)] = &queued(&core).await[..] else {
        panic!("one change waits");
    };
    assert_eq!(state, "pending");
    assert_eq!((change.event_id, change.occurrence), (id, second));
    // Only what changed goes up, so the rest follows the series.
    let moved = OccurrenceChange {
        summary: Some("Planning (long)".into()),
        starts_at: Some(at(9, 10, 30)),
        length: Some(HOUR + HOUR / 2),
        whole_day: Some(false),
        ..Default::default()
    };
    assert_eq!(change.change.as_ref(), Some(&moved));

    // Changed again before it went up, the change in its place takes what
    // the first changed along.
    let again = UpdateEventArgs {
        summary: "Planning (longer)".into(),
        ..edit.clone()
    };
    core.update_event(again.clone()).await.unwrap();
    let changes = queued(&core).await;
    let [(_, replaced), (latest, state)] = &changes[..] else {
        panic!("{changes:?}");
    };
    assert_eq!(
        (replaced.as_str(), state.as_str()),
        ("cancelled", "pending")
    );
    assert_eq!(
        latest.change.as_ref(),
        Some(&OccurrenceChange {
            summary: Some("Planning (longer)".into()),
            ..moved
        })
    );
    // Saved as it reads, it changes nothing.
    core.update_event(again).await.unwrap();
    assert_eq!(queued(&core).await.len(), 2);
    // The series has no occurrence an hour later.
    let error = core
        .update_event(UpdateEventArgs {
            occurrence: Some(second + HOUR),
            ..edit
        })
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::NotFound(_)), "{error}");
}

#[tokio::test]
async fn one_occurrence_deleted_is_left_out_here_then_on_its_server() {
    let (_tmp, core) = core().await;
    let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
    let third = at(16, 9, 0);
    core.delete_occurrence(id, third).await.unwrap();
    let starts: Vec<i64> = shown(&core, id).await.iter().map(|shown| shown.0).collect();
    assert_eq!(
        starts,
        [at(2, 9, 0), at(9, 9, 0), at(23, 9, 0), at(30, 9, 0)]
    );
    // The series leaves it out in its start's form, a SEQUENCE on, which
    // the next edit of the series goes above.
    let series = row(&core, id).await;
    let raw = series.ical_raw.unwrap();
    assert!(
        raw.contains("EXDATE;TZID=Europe/Madrid:20261116T100000"),
        "{raw}"
    );
    assert_eq!((parse_ics(&raw)[0].sequence, series.sequence), (2, 2));
    let [(deletion, state)] = &queued(&core).await[..] else {
        panic!("one change waits");
    };
    assert_eq!(state, "pending");
    assert_eq!(
        (deletion.event_id, deletion.occurrence, &deletion.change),
        (id, third, &None)
    );
    // Deleted again, it changes nothing.
    core.delete_occurrence(id, third).await.unwrap();
    assert_eq!(queued(&core).await.len(), 1);

    // An event that doesn't repeat is deleted.
    let once = made_here(
        &core,
        "/cal/once.ics",
        planning("", "").replace("RRULE:FREQ=WEEKLY;COUNT=5\r\n", ""),
    )
    .await;
    core.delete_occurrence(once, at(2, 9, 0)).await.unwrap();
    assert!(shown(&core, once).await.is_empty());
    assert!(row(&core, once).await.deleted);
}

#[tokio::test]
async fn every_event_changes_as_one_of_them_did() {
    let (_tmp, core) = core().await;
    // The second is left out, the third was moved to 12:00 on its own, and
    // the fourth has a title of its own.
    let own = |day: u32, start: &str, end: &str, title: &str| {
        format!(
            "BEGIN:VEVENT\r\nUID:planning@test\r\n\
             RECURRENCE-ID;TZID=Europe/Madrid:202611{day}T100000\r\n\
             DTSTART;TZID=Europe/Madrid:202611{day}T{start}\r\n\
             DTEND;TZID=Europe/Madrid:202611{day}T{end}\r\nSUMMARY:{title}\r\n\
             LOCATION:Room 1\r\nEND:VEVENT\r\n"
        )
    };
    let raw = planning(
        "EXDATE;TZID=Europe/Madrid:20261109T100000\r\n",
        &format!(
            "{}{}",
            own(16, "120000", "130000", "Planning"),
            own(23, "100000", "110000", "Retro")
        ),
    );
    let id = made_here(&core, "/cal/planning.ics", raw).await;

    // From the first, an hour later and with another title.
    let mut edit = planning_edit(
        id,
        at(2, 9, 0),
        "Planning (new)",
        at(2, 10, 0),
        at(2, 11, 0),
    );
    edit.series = true;
    core.update_event(edit).await.unwrap();
    assert_eq!(
        shown(&core, id).await,
        [
            occurrence(at(2, 10, 0), at(2, 11, 0), "Planning (new)", at(2, 10, 0)),
            // Moved on its own, it keeps its time, and takes the title it
            // had from the series.
            occurrence(
                at(16, 11, 0),
                at(16, 12, 0),
                "Planning (new)",
                at(16, 10, 0)
            ),
            occurrence(at(23, 10, 0), at(23, 11, 0), "Retro", at(23, 10, 0)),
            occurrence(
                at(30, 10, 0),
                at(30, 11, 0),
                "Planning (new)",
                at(30, 10, 0)
            ),
        ]
    );
    let series = row(&core, id).await;
    assert_eq!(
        (series.event.summary.as_deref(), series.event.starts_at),
        (Some("Planning (new)"), at(2, 10, 0))
    );
    assert_eq!(queued_edits(&core).await, 1);
    assert!(queued(&core).await.is_empty());
    let raw = series.ical_raw.unwrap();
    for line in [
        "EXDATE;TZID=Europe/Madrid:20261109T110000",
        "RECURRENCE-ID;TZID=Europe/Madrid:20261116T110000",
        "RECURRENCE-ID;TZID=Europe/Madrid:20261123T110000",
    ] {
        assert!(raw.contains(line), "{line} in {raw}");
    }

    // From the one moved on its own, another hour later: that one reads as
    // saved, and the others move as far.
    let mut edit = planning_edit(
        id,
        at(16, 10, 0),
        "Planning (new)",
        at(16, 12, 0),
        at(16, 13, 0),
    );
    edit.series = true;
    core.update_event(edit).await.unwrap();
    assert_eq!(
        shown(&core, id).await,
        [
            occurrence(at(2, 11, 0), at(2, 12, 0), "Planning (new)", at(2, 11, 0)),
            occurrence(
                at(16, 12, 0),
                at(16, 13, 0),
                "Planning (new)",
                at(16, 11, 0)
            ),
            occurrence(at(23, 11, 0), at(23, 12, 0), "Retro", at(23, 11, 0)),
            occurrence(
                at(30, 11, 0),
                at(30, 12, 0),
                "Planning (new)",
                at(30, 11, 0)
            ),
        ]
    );
}

#[tokio::test]
async fn a_change_waiting_to_go_up_stays_when_a_pull_brings_the_server_copy() {
    let (_tmp, core) = core().await;
    let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
    let second = at(9, 9, 0);
    let edit = planning_edit(id, second, "Planning", at(9, 10, 0), at(9, 11, 0));
    core.update_event(edit).await.unwrap();
    // A guest answered meanwhile, so a pull brings the server's newer copy,
    // without the change.
    let answered = planning("X-ANSWERED:yes\r\n", "");
    core.calendar_db
        .write(move |conn| {
            let series = parse_ics(&answered).remove(0);
            upsert_remote(
                conn,
                1,
                1,
                "/cal/planning.ics",
                "\"v2\"",
                &answered,
                &series,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(shown(&core, id).await[1].0, second);
    let changed = core
        .calendar_db
        .write(|conn| crate::caldav::task::keep_waiting_occurrences(conn, 1))
        .await
        .unwrap();
    assert!(changed);
    assert_eq!(
        shown(&core, id).await[1],
        occurrence(at(9, 10, 0), at(9, 11, 0), "Planning", second)
    );
    let kept = row(&core, id).await;
    assert_eq!(kept.etag.as_deref(), Some("\"v2\""));
    assert!(kept.ical_raw.unwrap().contains("X-ANSWERED:yes"));
    // Kept again, nothing changes.
    let changed = core
        .calendar_db
        .write(|conn| crate::caldav::task::keep_waiting_occurrences(conn, 1))
        .await
        .unwrap();
    assert!(!changed);
}

#[tokio::test]
async fn a_move_of_every_event_to_another_day_where_they_repeat_moves_one() {
    let (_tmp, core) = core().await;
    // At 22:00 in Madrid, 21:00 in UTC.
    let late = planning("", "")
        .replace("20261102T100000", "20261102T220000")
        .replace("20261102T110000", "20261102T230000");
    let id = made_here(&core, "/cal/late.ics", late).await;
    let second = at(9, 21, 0);
    // Two hours later is midnight in Madrid, the next day there, which the
    // series' weekly rule doesn't move to: that occurrence moves alone.
    let mut edit = planning_edit(id, second, "Planning", at(9, 23, 0), at(10, 0, 0));
    edit.series = true;
    core.update_event(edit).await.unwrap();
    let shown_now = shown(&core, id).await;
    assert_eq!(
        shown_now[..3],
        [
            occurrence(at(2, 21, 0), at(2, 22, 0), "Planning", at(2, 21, 0)),
            occurrence(at(9, 23, 0), at(10, 0, 0), "Planning", second),
            occurrence(at(16, 21, 0), at(16, 22, 0), "Planning", at(16, 21, 0)),
        ]
    );
    assert_eq!(row(&core, id).await.event.starts_at, at(2, 21, 0));
    assert_eq!(queued_edits(&core).await, 0);
    assert_eq!(queued(&core).await.len(), 1);
}

#[tokio::test]
async fn every_event_changed_from_one_takes_its_change_still_waiting_along() {
    let (_tmp, core) = core().await;
    let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
    let second = at(9, 9, 0);
    // Moved an hour on its own, and before that went up, every event
    // renamed from it.
    let moved = planning_edit(id, second, "Planning", at(9, 10, 0), at(9, 11, 0));
    core.update_event(moved.clone()).await.unwrap();
    let mut renamed = UpdateEventArgs {
        summary: "Review".into(),
        ..moved
    };
    renamed.series = true;
    core.update_event(renamed).await.unwrap();
    let shown_now = shown(&core, id).await;
    assert_eq!(
        shown_now[..3],
        [
            occurrence(at(2, 9, 0), at(2, 10, 0), "Review", at(2, 9, 0)),
            occurrence(at(9, 10, 0), at(9, 11, 0), "Review", second),
            occurrence(at(16, 9, 0), at(16, 10, 0), "Review", at(16, 9, 0)),
        ]
    );
    // The waiting move goes up with the new title, instead of bringing the
    // old title back after the series went up.
    let changes = queued(&core).await;
    let [(_, replaced), (latest, state)] = &changes[..] else {
        panic!("{changes:?}");
    };
    assert_eq!(
        (replaced.as_str(), state.as_str()),
        ("cancelled", "pending")
    );
    assert_eq!(latest.occurrence, second);
    assert_eq!(
        latest.change.as_ref(),
        Some(&OccurrenceChange {
            summary: Some("Review".into()),
            starts_at: Some(at(9, 10, 0)),
            whole_day: Some(false),
            ..Default::default()
        })
    );
    assert_eq!(queued_edits(&core).await, 1);
}

/// The server may have an event from a file already. What was changed here
/// before the event went up is then kept beside the server's.
#[tokio::test]
async fn a_changed_date_of_an_import_is_kept_beside_the_event_the_server_has() {
    use crate::caldav::http::{DavResponse, MockTransport};
    for change in ["", "changed", "deleted"] {
        let (_tmp, core) = core().await;
        let file = planning("", "");
        let import = core
            .import_events(file.clone().into_bytes(), Some(1))
            .await
            .unwrap();
        let id = import.added[0];
        let second = at(9, 9, 0);
        match change {
            "changed" => {
                core.update_event(UpdateEventArgs {
                    event_id: id,
                    summary: "Planning, moved".into(),
                    description: None,
                    location: Some("Room 1".into()),
                    join_url: None,
                    starts_at: second + HOUR,
                    ends_at: Some(second + 2 * HOUR),
                    all_day: false,
                    attendees: Vec::new(),
                    notify: false,
                    occurrence: Some(second),
                    series: false,
                })
                .await
                .unwrap();
            }
            "deleted" => core.delete_occurrence(id, second).await.unwrap(),
            _ => {}
        }
        let pushes: Vec<_> = core
            .calendar_db
            .read(|conn| caldav::route::pending(conn, 1, &[], &Default::default()))
            .await
            .unwrap()
            .pushes
            .into_values()
            .flatten()
            .collect();
        let answer = |status, body| DavResponse {
            status,
            etag: Some("\"v1\"".into()),
            body,
            ..Default::default()
        };
        let server = MockTransport::new(vec![answer(412, String::new()), answer(200, file)]);
        let synced = caldav::push::push_routed(
            &core.calendar_db,
            &core.bus,
            &server,
            1,
            "me@test.dev",
            &pushes,
        )
        .await
        .unwrap();
        assert_eq!(synced.calendar_error, None);
        let all = vec![
            at(2, 9, 0),
            at(9, 9, 0),
            at(16, 9, 0),
            at(23, 9, 0),
            at(30, 9, 0),
        ];
        let starts = |shown: Vec<(i64, i64, String, i64)>| -> Vec<i64> {
            shown.iter().map(|shown| shown.0).collect()
        };
        assert_eq!(starts(shown(&core, id).await), all);
        let copy: Option<i64> = core
            .calendar_db
            .read(move |conn| {
                let other = "SELECT MAX(id) FROM calendar_events WHERE id <> ?1";
                Ok(conn.query_row(other, [id], |row| row.get(0))?)
            })
            .await
            .unwrap();
        let mut kept = all;
        match change {
            "changed" => kept[1] += HOUR,
            "deleted" => {
                kept.remove(1);
            }
            _ => {
                assert_eq!(copy, None);
                continue;
            }
        }
        assert_eq!(starts(shown(&core, copy.unwrap()).await), kept, "{change}");
    }
}

/// A change of a date that failed for good, or that goes up just then, moves
/// along when the user moves the series here, as one that waits does, so its
/// date isn't taken for one the server lost (#2052).
#[tokio::test]
async fn changes_of_dates_follow_the_series_moved_here_whatever_their_state() {
    use crate::caldav::listing::tests::Server;
    for state in ["failed", "inflight"] {
        let (_tmp, core) = core().await;
        let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
        let second = at(9, 9, 0);
        let edit = planning_edit(id, second, "Planning (long)", second, second + HOUR);
        core.update_event(edit).await.unwrap();
        let (claimed, _) = queued(&core).await.remove(0);
        core.calendar_db
            .write(move |conn| {
                conn.execute("UPDATE pending_actions SET state = ?1", [state])?;
                Ok(())
            })
            .await
            .unwrap();
        core.update_event(UpdateEventArgs {
            occurrence: None,
            ..planning_edit(id, second, "Planning", at(2, 10, 0), at(2, 11, 0))
        })
        .await
        .unwrap();
        let changes = queued(&core).await;
        assert_eq!(
            (changes[0].0.occurrence, changes[0].1.as_str()),
            (second + HOUR, state)
        );
        // As it was claimed, the change waits for the series to go up.
        let server = Server::with(&["cal"]);
        let calendar = core
            .calendar_db
            .read(|conn| repo::caldav::get_calendar(conn, 1))
            .await
            .unwrap()
            .unwrap();
        let series = row(&core, id).await;
        let sent =
            caldav::push::put_occurrence(&core.calendar_db, &server, &series, &calendar, &claimed)
                .await;
        assert!(matches!(sent, Err(CoreError::Offline)), "{sent:?}");
        assert!(server.seen().is_empty());
        // Then the series is up, with the changed date in it.
        core.calendar_db
            .write(|conn| {
                conn.execute_batch(
                    "UPDATE calendar_events SET dirty = 0, server_raw = NULL;
                     UPDATE pending_actions SET state = 'pending' WHERE state = 'inflight';",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let ended = caldav::gone_dates::keep(&core.calendar_db, &core.bus, 1).await;
        assert!(!ended.unwrap(), "{state}");
        assert_eq!(kept_apart(&core).await, []);
    }
}

/// The events only this device has: their titles and starts.
async fn kept_apart(core: &Core) -> Vec<(String, i64)> {
    core.calendar_db
        .read(|conn| {
            Ok(conn
                .prepare(
                    "SELECT summary, starts_at FROM calendar_events
                     WHERE calendar_id IS NULL ORDER BY starts_at",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

/// The organizer can cancel a date with an entry of its own rather than leave
/// it out of the series, or the whole series. A change of the date made here
/// meanwhile is kept too.
#[tokio::test]
async fn a_change_of_a_date_cancelled_on_its_own_is_kept() {
    let own = planning(
        "",
        "BEGIN:VEVENT\r\nUID:planning@test\r\nSEQUENCE:2\r\nRECURRENCE-ID:20261109T090000Z\r\n\
         DTSTART:20261109T090000Z\r\nDTEND:20261109T100000Z\r\nSUMMARY:Called off\r\n\
         STATUS:CANCELLED\r\nEND:VEVENT\r\n",
    );
    for cancelled in [own, planning("STATUS:CANCELLED\r\n", "")] {
        let (_tmp, core) = core().await;
        let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
        let second = at(9, 9, 0);
        let edit = planning_edit(id, second, "Planning (long)", second, second + HOUR);
        core.update_event(edit).await.unwrap();
        core.calendar_db
            .write(move |conn| {
                repo::calendar::set_server_copy(conn, id, Some("\"v2\""), &cancelled)
            })
            .await
            .unwrap();
        for ended in [true, false] {
            let any = caldav::gone_dates::keep(&core.calendar_db, &core.bus, 1).await;
            assert_eq!(any.unwrap(), ended);
            assert_eq!(
                kept_apart(&core).await,
                [("Planning (long) (conflict copy)".to_owned(), second)]
            );
        }
        let raw = core
            .calendar_db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT ical_raw FROM calendar_events WHERE calendar_id IS NULL",
                    [],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap();
        assert!(
            !raw.contains("CANCELLED") && raw.contains("LOCATION:Room 1"),
            "{raw}"
        );
    }
}

/// A series deleted here takes the dates changed before along, also once its
/// server doesn't have it any more (#2059).
#[tokio::test]
async fn nothing_is_kept_of_a_series_deleted_here() {
    let (_tmp, core) = core().await;
    let id = made_here(&core, "/cal/planning.ics", planning("", "")).await;
    let second = at(9, 9, 0);
    let edit = planning_edit(id, second, "Planning (long)", second, second + HOUR);
    core.update_event(edit).await.unwrap();
    core.delete_event(id, false).await.unwrap();
    let kept = core
        .calendar_db
        .write(|conn| {
            let kept = repo::calendar::delete_by_href(conn, 1, "/cal/planning.ics")?;
            conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
            Ok(kept)
        })
        .await
        .unwrap();
    assert_eq!(kept, []);
    let ended = caldav::gone_dates::keep(&core.calendar_db, &core.bus, 1).await;
    assert!(!ended.unwrap());
    assert_eq!(kept_apart(&core).await, []);
}
