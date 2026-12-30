use std::sync::Mutex;

use super::*;
use crate::caldav::task::{QueuedAcknowledgement, QueuedReminders};
use crate::calendar::{IcsEvent, fmt_utc, parse_ics};
use crate::config::Paths;
use crate::db::repo::calendar::{insert_local, upsert_remote};
use crate::models::EventAttendee;

const HOUR: i64 = 60 * MINUTE_MS;
const MINUTE: i64 = MINUTE_MS;

/// Now, in whole seconds, as iCalendar text gives times.
fn now() -> i64 {
    now_ms() / 1000 * 1000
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
                 VALUES (1, 1, 'generic', 'https://dav.test/'),
                        (2, 1, 'microsoft', 'https://graph.test/');
                 INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (1, 1, 1, 'https://dav.test/cal/'), (2, 1, 2, 'graph-calendar');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (tmp, core)
}

/// An event made here, from `start` for an hour, with `guests`.
async fn made_here(core: &Core, uid: &str, start: i64, guests: &[&str]) -> i64 {
    let uid = uid.to_owned();
    let guests: Vec<EventAttendee> = guests
        .iter()
        .map(|email| EventAttendee {
            email: (*email).to_owned(),
            name: None,
            partstat: Some("NEEDS-ACTION".into()),
            answered_at: None,
            role: None,
            cutype: None,
        })
        .collect();
    core.calendar_db
        .write(move |conn| {
            insert_local(
                conn,
                1,
                None,
                &uid,
                "Standup",
                Some("Room 4"),
                None,
                Some("https://meet.example/j/1"),
                None,
                "me@test.dev",
                &guests,
                start,
                start + HOUR,
                false,
            )
        })
        .await
        .unwrap()
}

/// An event a calendar server keeps, from its iCalendar text.
async fn from_server(core: &Core, calendar_id: i64, href: &str, raw: String) -> i64 {
    let href = href.to_owned();
    core.calendar_db
        .write(move |conn| {
            let event = parse_ics(&raw).remove(0);
            upsert_remote(conn, 1, calendar_id, &href, "etag", &raw, &event)?;
            Ok(conn.query_row(
                "SELECT id FROM calendar_events WHERE caldav_href = ?1",
                [&href],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

fn server_event(uid: &str, start: i64, more: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:Review\r\n\
         DTSTART:{}\r\nDTEND:{}\r\n{more}END:VEVENT\r\nEND:VCALENDAR\r\n",
        fmt_utc(start),
        fmt_utc(start + HOUR),
    )
}

async fn edit(core: &Core, sql: String) {
    core.calendar_db
        .write(move |conn| {
            conn.execute_batch(&sql)?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Dispatch at `now`, with the system showing whatever it is asked to:
/// what it showed, and when to look again.
async fn shown_at(core: &Core, now: i64) -> (Vec<EventReminder>, Option<i64>) {
    answered_at(core, now, ReminderOutcome::Shown).await
}

async fn answered_at(
    core: &Core,
    now: i64,
    answer: ReminderOutcome,
) -> (Vec<EventReminder>, Option<i64>) {
    let shown = Mutex::new(Vec::new());
    let next = core
        .dispatch_reminders_at(now, showed_all, |reminders| {
            let outcomes = vec![answer; reminders.len()];
            shown.lock().unwrap().extend(reminders);
            std::future::ready(outcomes)
        })
        .await
        .unwrap();
    (shown.into_inner().unwrap(), next)
}

/// The system showed every reminder it was handed.
fn showed_all(handed: Vec<ReminderAhead>) -> std::future::Ready<Vec<bool>> {
    std::future::ready(vec![true; handed.len()])
}

fn keys(reminders: &[EventReminder]) -> Vec<(i64, i64)> {
    reminders
        .iter()
        .map(|reminder| (reminder.event_id, reminder.occurrence))
        .collect()
}

#[tokio::test]
async fn an_event_made_here_reminds_fifteen_minutes_ahead_once() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 20 * MINUTE;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;

    let (shown, next) = shown_at(&core, now).await;
    assert!(shown.is_empty());
    assert_eq!(next, Some(start - 15 * MINUTE));

    let (shown, next) = shown_at(&core, start - 15 * MINUTE).await;
    assert_eq!(
        shown,
        [EventReminder {
            account_id: 1,
            event_id: id,
            occurrence: 0,
            summary: "Standup".into(),
            location: Some("Room 4".into()),
            join_url: Some("https://meet.example/j/1".into()),
            starts_at: start,
            ends_at: start + HOUR,
            all_day: false,
        }]
    );
    // It comes down as the meeting ends.
    assert_eq!(next, Some(start + HOUR));
    assert!(shown_at(&core, start).await.0.is_empty(), "shown once");
}

#[tokio::test]
async fn the_default_reminders_are_the_settings() {
    let (_tmp, core) = core().await;
    let mut settings = core.get_settings().await.unwrap();
    settings.default_reminders = vec![60, 5, 5, -10, 0];
    core.set_settings(settings).await.unwrap();
    let now = now();
    let start = now + 2 * HOUR;
    made_here(&core, "a@flectar-mail", start, &[]).await;

    assert_eq!(shown_at(&core, now).await.1, Some(start - HOUR));
    assert_eq!(shown_at(&core, start - HOUR).await.0.len(), 1);
    assert_eq!(
        shown_at(&core, start - HOUR).await.1,
        Some(start - 5 * MINUTE)
    );
    assert_eq!(shown_at(&core, start - 5 * MINUTE).await.0.len(), 1);
    assert_eq!(shown_at(&core, start).await.0.len(), 1, "as it starts");
}

#[tokio::test]
async fn a_snoozed_reminder_shows_again_and_a_dismissed_one_does_not() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, 0)]);

    core.snooze_reminder(id, 0).await.unwrap();
    let snoozed = ShownReminder {
        account_id: 1,
        event_id: id,
        occurrence: 0,
    };
    assert_eq!(core.stale_reminders().await.unwrap(), [snoozed]);
    core.reminders_withdrawn(&[snoozed]).await.unwrap();
    assert!(core.stale_reminders().await.unwrap().is_empty());
    let (shown, next) = shown_at(&core, now + MINUTE).await;
    assert!(shown.is_empty());
    let wakes = next.unwrap();
    assert!((now + 5 * MINUTE..=now_ms() + 5 * MINUTE).contains(&wakes));

    assert_eq!(keys(&shown_at(&core, wakes).await.0), [(id, 0)]);
    core.dismiss_reminder(id, 0).await.unwrap();
    assert_eq!(core.stale_reminders().await.unwrap(), [snoozed]);
    assert!(shown_at(&core, start).await.0.is_empty());
}

#[tokio::test]
async fn joining_dismisses_and_gives_the_link() {
    let (_tmp, core) = core().await;
    let now = now();
    let id = made_here(&core, "a@flectar-mail", now + 5 * MINUTE, &[]).await;
    shown_at(&core, now).await;
    assert_eq!(
        core.join_from_reminder(id, 0).await.unwrap().as_deref(),
        Some("https://meet.example/j/1")
    );
    assert_eq!(core.stale_reminders().await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_occurrence_changed_on_its_own_reminds_as_its_vevent_has_it() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 30 * MINUTE;
    let original = start + 24 * HOUR;
    let moved = original + 30 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\n\
                 END:VALARM\r\n";
    // A daily meeting whose second occurrence was moved, with a title and
    // meeting link of its own.
    let raw = server_event(
        "daily@test",
        start,
        &format!(
            "RRULE:FREQ=DAILY;COUNT=3\r\n\
             X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n{alarm}"
        ),
    )
    .replace(
        "END:VCALENDAR\r\n",
        &format!(
            "BEGIN:VEVENT\r\nUID:daily@test\r\nRECURRENCE-ID:{}\r\nSUMMARY:Review, moved\r\n\
             DTSTART:{}\r\nDTEND:{}\r\n\
             X-GOOGLE-CONFERENCE:https://meet.google.com/ddd-eeee-fff\r\n{alarm}\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
            fmt_utc(original),
            fmt_utc(moved),
            fmt_utc(moved + HOUR),
        ),
    );
    let id = from_server(&core, 1, "/cal/daily.ics", raw).await;
    let told = |reminders: Vec<EventReminder>| {
        reminders
            .into_iter()
            .map(|reminder| {
                (
                    reminder.occurrence,
                    reminder.starts_at,
                    reminder.summary,
                    reminder.join_url,
                )
            })
            .collect::<Vec<_>>()
    };

    let (shown, _) = shown_at(&core, start - 15 * MINUTE).await;
    assert_eq!(
        told(shown),
        [(
            start,
            start,
            "Review".to_owned(),
            Some("https://meet.google.com/aaa-bbbb-ccc".to_owned())
        )]
    );
    let (shown, _) = shown_at(&core, moved - 15 * MINUTE).await;
    assert_eq!(
        told(shown),
        [(
            original,
            moved,
            "Review, moved".to_owned(),
            Some("https://meet.google.com/ddd-eeee-fff".to_owned())
        )]
    );
    assert_eq!(
        core.join_from_reminder(id, original)
            .await
            .unwrap()
            .as_deref(),
        Some("https://meet.google.com/ddd-eeee-fff")
    );
}

#[tokio::test]
async fn a_missed_reminder_shows_while_its_event_is_on() {
    let (_tmp, core) = core().await;
    let now = now();
    let on = made_here(&core, "on@flectar-mail", now - 30 * MINUTE, &[]).await;
    made_here(&core, "over@flectar-mail", now - 2 * HOUR, &[]).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(on, 0)]);
}

#[tokio::test]
async fn a_moved_event_reminds_again() {
    let (_tmp, core) = core().await;
    let now = now();
    let id = made_here(&core, "a@flectar-mail", now + 10 * MINUTE, &[]).await;
    shown_at(&core, now).await;

    let later = now + 3 * HOUR;
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET starts_at = {later}, ends_at = {} WHERE id = {id}",
            later + HOUR
        ),
    )
    .await;
    // What it said is wrong now.
    let stale = core.stale_reminders().await.unwrap();
    assert_eq!(stale.len(), 1);
    core.reminders_withdrawn(&stale).await.unwrap();
    let (shown, next) = shown_at(&core, now + MINUTE).await;
    assert!(shown.is_empty());
    assert_eq!(next, Some(later - 15 * MINUTE));
    assert_eq!(
        keys(&shown_at(&core, later - 15 * MINUTE).await.0),
        [(id, 0)]
    );
}

#[tokio::test]
async fn deleted_cancelled_declined_and_hidden_events_stop_reminding() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let deleted = made_here(&core, "deleted@flectar-mail", start, &[]).await;
    let cancelled = made_here(&core, "cancelled@flectar-mail", start, &[]).await;
    let declined = made_here(&core, "declined@flectar-mail", start, &[]).await;
    let hidden = from_server(
        &core,
        1,
        "/cal/hidden.ics",
        server_event(
            "hidden@test",
            start,
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    assert_eq!(shown_at(&core, now).await.0.len(), 4);

    edit(
        &core,
        format!(
            "DELETE FROM calendar_events WHERE id = {deleted};
             UPDATE calendar_events SET status = 'CANCELLED' WHERE id = {cancelled};
             UPDATE calendar_events SET rsvp_status = 'DECLINED' WHERE id = {declined};
             UPDATE calendars SET enabled = 0 WHERE id = 1;"
        ),
    )
    .await;
    let mut stale: Vec<i64> = core
        .stale_reminders()
        .await
        .unwrap()
        .into_iter()
        .map(|reminder| reminder.event_id)
        .collect();
    stale.sort_unstable();
    assert_eq!(stale, [deleted, cancelled, declined, hidden]);
}

#[tokio::test]
async fn an_invitation_from_mail_reminds_once_answered() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let mine = made_here(&core, "mine@example.com", start, &["me@test.dev"]).await;
    let listed = made_here(&core, "list@example.com", start, &["team@example.com"]).await;
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET is_local = 0, organizer = 'boss@example.com',
                 message_id = id + 40
             WHERE id IN ({mine}, {listed})"
        ),
    )
    .await;
    assert!(
        shown_at(&core, now).await.0.is_empty(),
        "unanswered invitations are silent"
    );

    edit(
        &core,
        format!(
            "UPDATE calendar_events SET rsvp_status = 'ACCEPTED' WHERE id = {mine};
             UPDATE calendar_events SET rsvp_status = 'TENTATIVE' WHERE id = {listed};"
        ),
    )
    .await;
    let mut shown = keys(&shown_at(&core, now).await.0);
    shown.sort_unstable();
    assert_eq!(shown, [(mine, 0), (listed, 0)]);
}

#[tokio::test]
async fn server_events_remind_by_their_own_alarms_only() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 2 * HOUR;
    let alarmed = from_server(
        &core,
        1,
        "/cal/alarmed.ics",
        server_event(
            "alarmed@test",
            start,
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT90M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    // No alarm: the user's calendar has none for it.
    from_server(
        &core,
        1,
        "/cal/plain.ics",
        server_event("plain@test", start, ""),
    )
    .await;
    // Dismissed on another device.
    from_server(
        &core,
        1,
        "/cal/done.ics",
        server_event(
            "done@test",
            start,
            &format!(
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nACKNOWLEDGED:{}\r\nEND:VALARM\r\n",
                fmt_utc(start - 50 * MINUTE)
            ),
        ),
    )
    .await;

    assert_eq!(shown_at(&core, now).await.1, Some(start - HOUR));
    assert_eq!(keys(&shown_at(&core, start - HOUR).await.0), [(alarmed, 0)]);
}

#[tokio::test]
async fn a_reminder_snoozed_or_dismissed_on_another_device_follows_here() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 15 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n";
    let copy = |more: String| server_event("a@test", start, &format!("{alarm}{more}"));
    let id = from_server(&core, 1, "/cal/a.ics", copy("END:VALARM\r\n".into())).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, 0)]);
    let shown = ShownReminder {
        account_id: 1,
        event_id: id,
        occurrence: 0,
    };

    // Snoozed there for five minutes: it comes down here, and back then.
    let (snoozed, again) = (now + MINUTE, now + 6 * MINUTE);
    from_server(
        &core,
        1,
        "/cal/a.ics",
        copy(format!(
            "ACKNOWLEDGED:{}\r\nEND:VALARM\r\nBEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\n\
             DESCRIPTION:Reminder\r\nTRIGGER;VALUE=DATE-TIME:{}\r\n\
             RELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n",
            fmt_utc(snoozed),
            fmt_utc(again),
        )),
    )
    .await;
    assert_eq!(core.stale_reminders().await.unwrap(), [shown]);
    core.reminders_withdrawn(&[shown]).await.unwrap();
    assert_eq!(shown_at(&core, snoozed).await, (Vec::new(), Some(again)));
    // The snooze is none of the event's own alarms.
    let choice = core.event_reminder_choice(id, None).await.unwrap();
    assert_eq!((choice.minutes, choice.others), (vec![15], 0));
    assert_eq!(keys(&shown_at(&core, again).await.0), [(id, 0)]);

    // Dismissed there once it came back: it comes down here for good.
    from_server(
        &core,
        1,
        "/cal/a.ics",
        copy(format!(
            "ACKNOWLEDGED:{}\r\nEND:VALARM\r\n",
            fmt_utc(again + MINUTE)
        )),
    )
    .await;
    assert_eq!(core.stale_reminders().await.unwrap(), [shown]);
    assert!(shown_at(&core, again + 2 * MINUTE).await.0.is_empty());
}

#[tokio::test]
async fn a_snooze_that_reaches_the_server_after_it_ends_shows_once() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 15 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n";
    let copy = |more: String| server_event("a@test", start, &format!("{alarm}{more}"));
    let id = from_server(&core, 1, "/cal/a.ics", copy("END:VALARM\r\n".into())).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, 0)]);

    // Snoozed while its server can't be reached: it comes back here as the
    // snooze ends.
    core.snooze_reminder(id, 0).await.unwrap();
    let shown = ShownReminder {
        account_id: 1,
        event_id: id,
        occurrence: 0,
    };
    core.reminders_withdrawn(&[shown]).await.unwrap();
    let wakes = shown_at(&core, now + MINUTE).await.1.unwrap();
    assert_eq!(keys(&shown_at(&core, wakes).await.0), [(id, 0)]);

    // The server has the snooze only after that, and its copy comes back
    // with it (RFC 9074): the reminder on screen stays, and shows no more.
    from_server(
        &core,
        1,
        "/cal/a.ics",
        copy(format!(
            "ACKNOWLEDGED:{}\r\nEND:VALARM\r\nBEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\n\
             DESCRIPTION:Reminder\r\nTRIGGER;VALUE=DATE-TIME:{}\r\n\
             RELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n",
            fmt_utc(now),
            fmt_utc(wakes),
        )),
    )
    .await;
    let later = wakes + 4 * MINUTE;
    let settings = core.get_settings().await.unwrap();
    let current = core.plan_reminders(&settings, later).await.unwrap().current;
    let state = core
        .calendar_db
        .read(move |conn| repo::event_reminders::get(conn, id, 0))
        .await
        .unwrap()
        .unwrap();
    assert!(state.on_screen());
    assert_eq!(current.get(&(id, 0)), Some(&state.due_at));
    assert!(shown_at(&core, later).await.0.is_empty());
}

#[tokio::test]
async fn a_snooze_kept_with_the_series_brings_back_its_occurrence() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 15 * MINUTE;
    let tomorrow = start + 24 * HOUR;
    let alarm = "RRULE:FREQ=DAILY;COUNT=3\r\n\
                 BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n";
    let copy = |more: String| server_event("daily@test", start, &format!("{alarm}{more}"));
    let id = from_server(&core, 1, "/cal/daily.ics", copy("END:VALARM\r\n".into())).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, start)]);
    let shown = ShownReminder {
        account_id: 1,
        event_id: id,
        occurrence: start,
    };

    // Snoozed on another device for five minutes, as a JMAP server keeps
    // that: with the series' alarms (JMAP Calendars §6.3).
    let (snoozed, again) = (now + MINUTE, now + 6 * MINUTE);
    from_server(
        &core,
        1,
        "/cal/daily.ics",
        copy(format!(
            "ACKNOWLEDGED:{}\r\nEND:VALARM\r\nBEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\n\
             TRIGGER;VALUE=DATE-TIME:{}\r\nRELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n",
            fmt_utc(snoozed),
            fmt_utc(again),
        )),
    )
    .await;
    assert_eq!(core.stale_reminders().await.unwrap(), [shown]);
    core.reminders_withdrawn(&[shown]).await.unwrap();
    assert_eq!(shown_at(&core, snoozed).await, (Vec::new(), Some(again)));
    // It comes back for that occurrence, and the next one reminds as ever.
    assert_eq!(keys(&shown_at(&core, again).await.0), [(id, start)]);
    assert_eq!(
        keys(&shown_at(&core, tomorrow - 15 * MINUTE).await.0),
        [(id, tomorrow)]
    );
}

#[tokio::test]
async fn an_alarm_that_repeats_shows_again_until_dismissed() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + HOUR;
    let id = from_server(
        &core,
        1,
        "/cal/repeat.ics",
        server_event(
            "repeat@test",
            start,
            "BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT10M\r\nREPEAT:2\r\nDURATION:PT5M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    let (shown, next) = shown_at(&core, start - 10 * MINUTE).await;
    assert_eq!(keys(&shown), [(id, 0)]);
    assert_eq!(next, Some(start - 5 * MINUTE));
    assert_eq!(shown_at(&core, start - 5 * MINUTE).await.0.len(), 1);
    core.dismiss_reminder(id, 0).await.unwrap();
    assert!(shown_at(&core, start).await.0.is_empty());
}

#[tokio::test]
async fn outlook_events_remind_as_outlook_says() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 2 * HOUR;
    let event = |uid: &str, reminder_minutes| IcsEvent {
        uid: uid.into(),
        summary: Some("Sync".into()),
        starts_at_ms: start,
        ends_at_ms: Some(start + HOUR),
        reminder_minutes,
        ..Default::default()
    };
    let (on, off) = (event("on", Some(30)), event("off", None));
    let id = core
        .calendar_db
        .write(move |conn| {
            upsert_remote(conn, 1, 2, "graph-on", "e", "", &on)?;
            upsert_remote(conn, 1, 2, "graph-off", "e", "", &off)?;
            Ok(conn.query_row(
                "SELECT id FROM calendar_events WHERE caldav_href = 'graph-on'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        keys(&shown_at(&core, start - 30 * MINUTE).await.0),
        [(id, 0)]
    );
}

#[tokio::test]
async fn each_occurrence_of_a_repeating_event_has_its_reminder() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + HOUR;
    let id = made_here(&core, "daily@flectar-mail", start, &[]).await;
    edit(
        &core,
        format!("UPDATE calendar_events SET rrule = 'FREQ=DAILY;COUNT=3' WHERE id = {id}"),
    )
    .await;
    assert_eq!(
        keys(&shown_at(&core, start - 15 * MINUTE).await.0),
        [(id, start)]
    );
    let tomorrow = crate::caldav::rrule::expand(
        "FREQ=DAILY;COUNT=3",
        start,
        HOUR,
        false,
        None,
        start + HOUR,
        start + 3 * 24 * HOUR,
    )
    .unwrap()[0]
        .start;
    assert_eq!(
        keys(&shown_at(&core, tomorrow - 15 * MINUTE).await.0),
        [(id, tomorrow)]
    );
}

#[tokio::test]
async fn all_day_events_remind_only_by_their_alarms_from_midnight_here() {
    let (_tmp, core) = core().await;
    let now = now();
    // A day some days ahead, stored as an all-day event is: midnight UTC.
    let date = chrono::DateTime::from_timestamp_millis(now + 3 * 24 * HOUR)
        .unwrap()
        .date_naive();
    let stored = date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();
    let raw = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:holiday@test\r\nSUMMARY:Holiday\r\n\
         DTSTART;VALUE=DATE:{0}\r\nDTEND;VALUE=DATE:{1}\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15H\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        date.format("%Y%m%d"),
        date.succ_opt().unwrap().format("%Y%m%d"),
    );
    let id = from_server(&core, 1, "/cal/holiday.ics", raw).await;
    let made = made_here(&core, "day@flectar-mail", stored, &[]).await;
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET all_day = 1, ends_at = {} WHERE id = {made}",
            stored + 24 * HOUR
        ),
    )
    .await;

    let midnight = local_midnight(stored).unwrap();
    assert!(shown_at(&core, midnight - 15 * HOUR - 1).await.0.is_empty());
    let (shown, _) = shown_at(&core, midnight - 15 * HOUR).await;
    assert_eq!(keys(&shown), [(id, 0)]);
    assert_eq!(
        (shown[0].starts_at, shown[0].ends_at),
        (midnight, local_midnight(stored + 24 * HOUR).unwrap())
    );
    assert!(shown[0].all_day);
}

#[tokio::test]
async fn reminders_turned_off_are_given_up_unseen() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    made_here(&core, "a@flectar-mail", start, &[]).await;
    let mut settings = core.get_settings().await.unwrap();
    settings.event_reminders = false;
    core.set_settings(settings.clone()).await.unwrap();
    core.dispatch_reminders_at(
        now,
        showed_all,
        |_| -> std::future::Ready<Vec<ReminderOutcome>> { panic!("shown while reminders are off") },
    )
    .await
    .unwrap();

    settings.event_reminders = true;
    core.set_settings(settings).await.unwrap();
    assert!(shown_at(&core, now + MINUTE).await.0.is_empty());
}

#[tokio::test]
async fn hiding_calendar_withdraws_reminders_without_changing_the_preference() {
    let (_tmp, core) = core().await;
    let now = now();
    let first = made_here(&core, "first", now + 10 * MINUTE, &[]).await;
    made_here(&core, "third", now + 90 * MINUTE, &[]).await;
    assert_eq!(shown_at(&core, now).await.0.len(), 1);
    assert!(!core.reminders_ahead_at(now, 10).await.unwrap().is_empty());
    core.update_settings(|s| s.sections.calendar = false)
        .await
        .unwrap();
    assert!(core.get_settings().await.unwrap().event_reminders);
    assert_eq!(core.stale_reminders().await.unwrap().len(), 1);
    // A reminder already due by the time the section returns.
    made_here(&core, "second", now + 11 * MINUTE, &[]).await;
    assert!(core.reminders_ahead_at(now, 10).await.unwrap().is_empty());
    let (shown, wake) = shown_at(&core, now).await;
    assert!(shown.is_empty());
    assert_eq!(wake, None);
    assert!(core.join_from_reminder(first, 0).await.unwrap().is_none());
    core.update_settings(|s| s.sections.calendar = true)
        .await
        .unwrap();
    assert!(shown_at(&core, now + 7 * MINUTE).await.0.is_empty());
    assert_eq!(
        core.reminders_ahead_at(now + 7 * MINUTE, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn resuming_calendar_keeps_the_next_repeat_of_a_missed_alarm() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 9 * MINUTE;
    let id = from_server(
        &core,
        1,
        "/cal/repeat.ics",
        server_event(
            "repeat@test",
            start,
            "BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT10M\r\nREPEAT:2\r\nDURATION:PT5M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    core.update_settings(|s| s.sections.calendar = false)
        .await
        .unwrap();
    core.update_settings(|s| s.sections.calendar = true)
        .await
        .unwrap();
    let (shown, wake) = shown_at(&core, now).await;
    assert!(shown.is_empty());
    assert_eq!(wake, Some(start - 5 * MINUTE));
    assert_eq!(
        keys(&shown_at(&core, start - 5 * MINUTE).await.0),
        [(id, 0)]
    );
}

#[tokio::test]
async fn turning_reminders_off_takes_them_down() {
    let (_tmp, core) = core().await;
    let now = now();
    made_here(&core, "a@flectar-mail", now + 10 * MINUTE, &[]).await;
    shown_at(&core, now).await;
    assert!(core.stale_reminders().await.unwrap().is_empty());
    let mut settings = core.get_settings().await.unwrap();
    settings.event_reminders = false;
    core.set_settings(settings).await.unwrap();
    assert_eq!(core.stale_reminders().await.unwrap().len(), 1);
    assert_eq!(core.shown_reminders().await.unwrap().len(), 1);
}

#[tokio::test]
async fn what_the_system_refuses_is_tried_again_or_given_up() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    let (shown, next) = answered_at(&core, now, ReminderOutcome::Retry("busy".into())).await;
    assert_eq!(keys(&shown), [(id, 0)]);
    assert_eq!(next, Some(now + RETRY_MS));
    assert!(shown_at(&core, now + RETRY_MS - 1).await.0.is_empty());
    let (shown, _) = answered_at(
        &core,
        now + RETRY_MS,
        ReminderOutcome::Unavailable("notifications are off".into()),
    )
    .await;
    assert_eq!(keys(&shown), [(id, 0)]);
    assert!(shown_at(&core, now + 2 * RETRY_MS).await.0.is_empty());
}

#[tokio::test]
async fn a_profile_without_a_calendar_store_keeps_it_that_way() {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
    assert_eq!(shown_at(&core, now()).await, (Vec::new(), None));
    assert!(core.stale_reminders().await.unwrap().is_empty());
    assert!(core.reminders_ahead(10).await.unwrap().is_empty());
    core.reminders_handed(&[]).await.unwrap();
    assert!(!core.paths.calendar_db_file().exists());
}

/// The reminders ahead by event, occurrence and the time each shows at.
fn times(ahead: &[ReminderAhead]) -> Vec<(i64, i64, i64)> {
    ahead
        .iter()
        .map(|ahead| (ahead.reminder.event_id, ahead.reminder.occurrence, ahead.at))
        .collect()
}

#[tokio::test]
async fn the_reminders_ahead_are_the_alarms_yet_to_go_off() {
    let (_tmp, core) = core().await;
    let now = now();
    let made = made_here(&core, "a@flectar-mail", now + 2 * HOUR, &[]).await;
    let start = now + 3 * HOUR;
    let alarmed = from_server(
        &core,
        1,
        "/cal/alarmed.ics",
        server_event(
            "alarmed@test",
            start,
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;RELATED=END:PT5M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    // Due in a moment: the app, running as it hands them, shows it itself.
    made_here(&core, "soon@flectar-mail", now + 15 * MINUTE + 2_000, &[]).await;

    let ahead = core.reminders_ahead_at(now, 10).await.unwrap();
    assert_eq!(
        times(&ahead),
        [
            (made, 0, now + 2 * HOUR - 15 * MINUTE),
            (alarmed, 0, start - HOUR),
            (alarmed, 0, start - 10 * MINUTE),
        ],
        "the soonest first, each time once, and none once the event is over"
    );
    assert_eq!(ahead[0].reminder.summary, "Standup");
    assert_eq!(ahead[1].reminder.summary, "Review");
    assert_eq!(
        times(&core.reminders_ahead_at(now, 2).await.unwrap()),
        times(&ahead[..2])
    );

    let mut settings = core.get_settings().await.unwrap();
    settings.event_reminders = false;
    core.set_settings(settings).await.unwrap();
    assert!(core.reminders_ahead_at(now, 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_reminder_handed_to_the_system_shows_from_it_alone() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let handed = made_here(&core, "handed@flectar-mail", start, &[]).await;
    let kept = made_here(&core, "kept@flectar-mail", start, &[]).await;
    // Handed while their alarms were still to go off, and the system took
    // one of the two.
    let before = now - 10 * MINUTE;
    let ahead = core.reminders_ahead_at(before, 10).await.unwrap();
    assert_eq!(ahead.len(), 2);
    let held: Vec<ReminderAhead> = ahead
        .into_iter()
        .filter(|ahead| ahead.reminder.event_id == handed)
        .collect();
    core.reminders_handed_at(before, &held).await.unwrap();

    assert_eq!(keys(&shown_at(&core, now).await.0), [(kept, 0)]);
    // The system shows it, as far as the app knows: it comes down once
    // dismissed, as the one the app showed.
    assert_eq!(core.shown_reminders().await.unwrap().len(), 2);
    assert!(core.stale_reminders().await.unwrap().is_empty());
    core.dismiss_reminder(handed, 0).await.unwrap();
    assert_eq!(
        core.stale_reminders().await.unwrap(),
        [ShownReminder {
            account_id: 1,
            event_id: handed,
            occurrence: 0,
        }]
    );
    assert!(shown_at(&core, now + MINUTE).await.0.is_empty());
}

#[tokio::test]
async fn a_reminder_taken_back_from_the_system_shows_from_the_app() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + HOUR;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    let ahead = core.reminders_ahead_at(now, 10).await.unwrap();
    core.reminders_handed_at(now, &ahead).await.unwrap();
    // The event moved, and the system was handed its new time only.
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET starts_at = {}, ends_at = {} WHERE id = {id}",
            start + HOUR,
            start + 2 * HOUR
        ),
    )
    .await;
    let moved = core.reminders_ahead_at(now + MINUTE, 10).await.unwrap();
    assert_eq!(times(&moved), [(id, 0, start + 45 * MINUTE)]);
    core.reminders_handed_at(now + MINUTE, &moved)
        .await
        .unwrap();
    // Moved back where it was: the system no longer holds that time.
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET starts_at = {start}, ends_at = {} WHERE id = {id}",
            start + HOUR
        ),
    )
    .await;
    assert_eq!(
        keys(&shown_at(&core, start - 15 * MINUTE).await.0),
        [(id, 0)]
    );
}

#[tokio::test]
async fn a_snoozed_reminder_comes_back_from_the_system() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, 0)]);
    core.snooze_reminder(id, 0).await.unwrap();
    let ahead = core.reminders_ahead_at(now, 10).await.unwrap();
    let [back] = times(&ahead)[..] else {
        panic!("one return: {ahead:?}");
    };
    assert_eq!((back.0, back.1), (id, 0));
    assert!((now + 5 * MINUTE..=now_ms() + 5 * MINUTE).contains(&back.2));
    core.reminders_handed_at(now, &ahead).await.unwrap();

    assert!(shown_at(&core, back.2).await.0.is_empty());
    assert_eq!(core.shown_reminders().await.unwrap().len(), 1);
    assert!(
        core.reminders_ahead_at(back.2, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_reminder_the_system_showed_is_answered_before_the_app_looks() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let snoozed = made_here(&core, "snoozed@flectar-mail", start, &[]).await;
    let dismissed = made_here(&core, "dismissed@flectar-mail", start, &[]).await;
    // Handed while their alarms were still to go off. The system showed
    // both by itself, and each was answered there before the app looked.
    let before = now - 10 * MINUTE;
    let ahead = core.reminders_ahead_at(before, 10).await.unwrap();
    core.reminders_handed_at(before, &ahead).await.unwrap();
    core.snooze_reminder(snoozed, 0).await.unwrap();
    core.dismiss_reminder(dismissed, 0).await.unwrap();

    // Both come down, and the snoozed one comes back from the system.
    let mut stale = core.stale_reminders().await.unwrap();
    stale.sort();
    assert_eq!(
        stale
            .iter()
            .map(|reminder| reminder.event_id)
            .collect::<Vec<_>>(),
        [snoozed, dismissed]
    );
    let ahead = core.reminders_ahead_at(now, 10).await.unwrap();
    let [back] = times(&ahead)[..] else {
        panic!("one return: {ahead:?}");
    };
    assert_eq!((back.0, back.1), (snoozed, 0));
    assert!(shown_at(&core, now).await.0.is_empty());
}

#[tokio::test]
async fn a_reminder_the_system_did_not_show_shows_from_the_app() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let dropped = made_here(&core, "dropped@flectar-mail", start, &[]).await;
    let showed = made_here(&core, "showed@flectar-mail", start, &[]).await;
    // Both handed while their alarms were still to go off. The system
    // showed one and dropped the other, as Windows drops one whose time
    // passed while the computer was off.
    let before = now - 10 * MINUTE;
    let ahead = core.reminders_ahead_at(before, 10).await.unwrap();
    core.reminders_handed_at(before, &ahead).await.unwrap();
    let asked = Mutex::new(Vec::new());
    let published = Mutex::new(Vec::new());
    core.dispatch_reminders_at(
        now,
        |handed| {
            let answers = handed
                .iter()
                .map(|ahead| ahead.reminder.event_id == showed)
                .collect();
            asked.lock().unwrap().extend(times(&handed));
            std::future::ready(answers)
        },
        |reminders| {
            let outcomes = vec![ReminderOutcome::Shown; reminders.len()];
            published.lock().unwrap().extend(reminders);
            std::future::ready(outcomes)
        },
    )
    .await
    .unwrap();

    // Asked about both, at the time each was handed for; the app showed
    // the dropped one itself.
    let alarm = start - 15 * MINUTE;
    let mut asked = asked.into_inner().unwrap();
    asked.sort_unstable();
    assert_eq!(asked, [(dropped, 0, alarm), (showed, 0, alarm)]);
    assert_eq!(keys(&published.into_inner().unwrap()), [(dropped, 0)]);
    // Both are shown now, and neither shows again.
    assert_eq!(core.shown_reminders().await.unwrap().len(), 2);
    assert!(shown_at(&core, now + MINUTE).await.0.is_empty());
}

#[tokio::test]
async fn a_reminder_opened_from_the_system_does_not_show_again() {
    let (_tmp, core) = core().await;
    let now = now();
    let opened = made_here(&core, "opened@flectar-mail", now + 10 * MINUTE, &[]).await;
    let other = made_here(&core, "other@flectar-mail", now + 10 * MINUTE, &[]).await;
    // Both handed while their alarms were still to go off and shown by
    // the system. One was clicked, which took it away and opened its event
    // before the app looked, and the system says it didn't show that one.
    let before = now - 10 * MINUTE;
    let ahead = core.reminders_ahead_at(before, 10).await.unwrap();
    core.reminders_handed_at(before, &ahead).await.unwrap();
    core.reminder_opened(opened, 0).await.unwrap();
    // One not due isn't kept.
    let later = made_here(&core, "later@flectar-mail", now + DAY_MS, &[]).await;
    core.reminder_opened(later, 0).await.unwrap();

    let asked = Mutex::new(Vec::new());
    core.dispatch_reminders_at(
        now,
        |handed| {
            asked.lock().unwrap().extend(times(&handed));
            std::future::ready(vec![false; handed.len()])
        },
        |reminders| {
            assert_eq!(keys(&reminders), [(other, 0)]);
            std::future::ready(vec![ReminderOutcome::Shown; reminders.len()])
        },
    )
    .await
    .unwrap();
    assert_eq!(
        asked.into_inner().unwrap(),
        [(other, 0, now + 10 * MINUTE - 15 * MINUTE)]
    );
    let mut shown = core
        .shown_reminders()
        .await
        .unwrap()
        .iter()
        .map(|shown| shown.event_id)
        .collect::<Vec<_>>();
    shown.sort_unstable();
    assert_eq!(shown, [opened, other]);
}

#[tokio::test]
async fn a_reminder_answered_while_the_system_is_asked_stays_answered() {
    let (_tmp, core) = core().await;
    let now = now();
    let id = made_here(&core, "answered@flectar-mail", now + 10 * MINUTE, &[]).await;
    // Handed while its alarm was still to go off, and answered from the
    // system's notification while the app asks whether the system showed
    // it, which the notification center then no longer holds.
    let before = now - 10 * MINUTE;
    let ahead = core.reminders_ahead_at(before, 10).await.unwrap();
    core.reminders_handed_at(before, &ahead).await.unwrap();
    let core = &core;
    core.dispatch_reminders_at(
        now,
        |handed| async move {
            core.snooze_reminder(id, 0).await.unwrap();
            vec![false; handed.len()]
        },
        |_| -> std::future::Ready<Vec<ReminderOutcome>> { panic!("shown again once answered") },
    )
    .await
    .unwrap();

    let state = core
        .calendar_db
        .read(move |conn| repo::event_reminders::get(conn, id, 0))
        .await
        .unwrap()
        .unwrap();
    assert!(
        state.next_at.is_some_and(|at| at >= now + 5 * MINUTE),
        "{state:?}"
    );
}

#[tokio::test]
async fn a_reminder_answered_as_it_shows_stays_answered() {
    let (_tmp, core) = core().await;
    let now = now();
    let id = made_here(&core, "a@flectar-mail", now + 10 * MINUTE, &[]).await;
    assert_eq!(keys(&shown_at(&core, now).await.0), [(id, 0)]);
    core.snooze_reminder(id, 0).await.unwrap();
    // Back once the snooze is over, and snoozed again as it shows, before
    // the app keeps it as shown.
    let core = &core;
    core.dispatch_reminders_at(now + 6 * MINUTE, showed_all, |reminders| async move {
        assert_eq!(keys(&reminders), [(id, 0)]);
        core.snooze_reminder(id, 0).await.unwrap();
        vec![ReminderOutcome::Shown]
    })
    .await
    .unwrap();
    let state = core
        .calendar_db
        .read(move |conn| repo::event_reminders::get(conn, id, 0))
        .await
        .unwrap()
        .unwrap();
    assert!(
        state.next_at.is_some_and(|at| at >= now + 5 * MINUTE),
        "{state:?}"
    );
}

#[tokio::test]
async fn the_system_keeps_what_it_showed_until_its_occurrence_is_over() {
    let (_tmp, core) = core().await;
    let now = now();
    let row = |id: i64, at: i64, ends_at: i64| (id, 0, at, ends_at);
    core.calendar_db
        .write(move |conn| {
            repo::event_reminders::hand(
                conn,
                &[
                    row(1, now - HOUR, now + HOUR),
                    row(2, now - 3 * DAY_MS, now - 2 * DAY_MS),
                    row(3, now + HOUR, now + 2 * HOUR),
                ],
                now,
            )?;
            // Handed again: the past stays, the times to come are these.
            repo::event_reminders::hand(conn, &[row(4, now + HOUR, now + 2 * HOUR)], now)
        })
        .await
        .unwrap();
    let handed = core
        .calendar_db
        .read(|conn| repo::event_reminders::handed(conn))
        .await
        .unwrap();
    assert_eq!(
        handed,
        HashSet::from([(1, 0, now - HOUR), (4, 0, now + HOUR)])
    );
}

#[test]
fn the_default_reminders_are_kept_within_bounds() {
    let settings = Settings {
        default_reminders: vec![10, 10, -5, 0, 1, 2, 3, 4, 50_000],
        ..Settings::default()
    };
    let minutes: Vec<i64> = default_alarms(&settings)
        .into_iter()
        .map(|alarm| match alarm.trigger {
            alarms::Trigger::Start(offset) => -offset / MINUTE_MS,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(minutes, [0, 1, 2, 3, 4]);
}

/// The reminders actions waiting, by the event each is for.
async fn queued_reminders(core: &Core) -> Vec<i64> {
    core.calendar_db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT payload FROM pending_actions WHERE kind = 'cal_reminders' ORDER BY id",
            )?;
            let payloads = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(payloads
                .iter()
                .map(|payload| {
                    serde_json::from_str::<QueuedReminders>(payload)
                        .unwrap()
                        .event_id
                })
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn reminders_chosen_for_an_event_apply_at_once_and_wait_for_its_server() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 3 * HOUR;
    let id = from_server(
        &core,
        1,
        "/cal/review.ics",
        server_event(
            "review@test",
            start,
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;RELATED=END:-PT5M\r\nEND:VALARM\r\n",
        ),
    )
    .await;
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap(),
        ReminderChoice {
            minutes: vec![60],
            defaults: false,
            others: 1,
            most: MAX_DEFAULT_REMINDERS,
            changeable: true,
        }
    );

    let chosen = core
        .choose_event_reminders(id, None, vec![30, 10, 10, -5, MAX_LEAD_MINUTES + 1])
        .await
        .unwrap();
    assert_eq!(chosen.minutes, [10, 30]);
    assert_eq!((chosen.defaults, chosen.others), (false, 1));
    assert_eq!(queued_reminders(&core).await, [id]);
    // The choice reminds here before the server has it.
    assert_eq!(shown_at(&core, now).await.1, Some(start - 30 * MINUTE));

    // Once the server has them, its copy reminds again, as other devices
    // change it.
    let minutes = chosen.minutes.clone();
    core.calendar_db
        .write(move |conn| repo::event_reminders::chosen_reached_server(conn, id, &minutes, false))
        .await
        .unwrap();
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        [60]
    );
}

#[tokio::test]
async fn a_newer_choice_waits_for_its_own_turn() {
    let (_tmp, core) = core().await;
    let start = now() + 3 * HOUR;
    let id = from_server(&core, 1, "/cal/a.ics", server_event("a@test", start, "")).await;
    core.choose_event_reminders(id, None, vec![10])
        .await
        .unwrap();
    core.choose_event_reminders(id, None, vec![20])
        .await
        .unwrap();
    core.calendar_db
        .write(move |conn| repo::event_reminders::chosen_reached_server(conn, id, &[10], false))
        .await
        .unwrap();
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        [20]
    );
}

#[tokio::test]
async fn an_event_made_here_has_the_default_reminders_until_it_is_on_a_server() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 3 * HOUR;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    let choice = core.event_reminder_choice(id, None).await.unwrap();
    assert_eq!((choice.minutes, choice.defaults), (vec![15], true));

    // On a server, it reminds as the copy there says: it went up with the
    // defaults, and nothing reminds when they were taken away elsewhere.
    let raw = server_event("a@flectar-mail", start, "");
    edit(
        &core,
        format!(
            "UPDATE calendar_events SET calendar_id = 1, caldav_href = '/cal/a.ics',
                 ical_raw = '{raw}' WHERE id = {id}"
        ),
    )
    .await;
    let choice = core.event_reminder_choice(id, None).await.unwrap();
    assert_eq!((choice.minutes, choice.defaults), (Vec::new(), false));
    assert_eq!(shown_at(&core, now).await.1, Some(now + LOOK_AGAIN_MS));
}

#[tokio::test]
async fn choosing_for_an_event_on_no_server_keeps_it_here() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 3 * HOUR;
    let id = made_here(&core, "a@flectar-mail", start, &[]).await;
    let chosen = core
        .choose_event_reminders(id, None, Vec::new())
        .await
        .unwrap();
    assert_eq!((chosen.minutes, chosen.defaults), (Vec::new(), false));
    assert!(queued_reminders(&core).await.is_empty());
    assert!(shown_at(&core, start - 15 * MINUTE).await.0.is_empty());

    core.choose_event_reminders(id, None, vec![120])
        .await
        .unwrap();
    assert_eq!(shown_at(&core, now).await.1, Some(start - 2 * HOUR));
}

#[tokio::test]
async fn outlook_keeps_one_reminder_for_a_whole_series() {
    let (_tmp, core) = core().await;
    let start = now() + 3 * HOUR;
    let occurrence = |uid: &str, at: i64| IcsEvent {
        uid: uid.into(),
        summary: Some("Weekly".into()),
        starts_at_ms: at,
        ends_at_ms: Some(at + HOUR),
        reminder_minutes: Some(15),
        ..Default::default()
    };
    let (first, second) = (
        occurrence("week-1", start),
        occurrence("week-2", start + 7 * 24 * HOUR),
    );
    let ids: Vec<i64> = core
        .calendar_db
        .write(move |conn| {
            upsert_remote(conn, 1, 2, "graph-week-1", "e", "", &first)?;
            upsert_remote(conn, 1, 2, "graph-week-2", "e", "", &second)?;
            for href in ["graph-week-1", "graph-week-2"] {
                repo::calendar::set_series_master(conn, 2, href, "graph-series", "series@x")?;
            }
            let mut statement =
                conn.prepare("SELECT id FROM calendar_events ORDER BY caldav_href")?;
            let ids = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            Ok(ids)
        })
        .await
        .unwrap();
    let choice = core.event_reminder_choice(ids[0], None).await.unwrap();
    assert_eq!((choice.minutes, choice.most), (vec![15], 1));

    let chosen = core
        .choose_event_reminders(ids[0], None, vec![30, 10])
        .await
        .unwrap();
    assert_eq!(chosen.minutes, [10]);
    assert_eq!(
        core.event_reminder_choice(ids[1], None)
            .await
            .unwrap()
            .minutes,
        [10],
        "the series' other occurrence"
    );
    let first = ids[0];
    core.calendar_db
        .write(move |conn| repo::event_reminders::chosen_reached_server(conn, first, &[10], true))
        .await
        .unwrap();
    for id in ids {
        let source = core
            .calendar_db
            .read(move |conn| Ok(repo::event_reminders::sources(conn, &[id])?.remove(&id)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((source.reminder_minutes, source.chosen), (Some(10), None));
    }
}

#[tokio::test]
async fn a_calendar_the_user_may_only_read_keeps_its_reminders() {
    let (_tmp, core) = core().await;
    let start = now() + 3 * HOUR;
    let id = from_server(&core, 1, "/cal/a.ics", server_event("a@test", start, "")).await;
    edit(
        &core,
        "UPDATE calendars SET read_only = 1 WHERE id = 1".into(),
    )
    .await;
    assert!(
        !core
            .event_reminder_choice(id, None)
            .await
            .unwrap()
            .changeable
    );
    assert!(
        core.choose_event_reminders(id, None, vec![10])
            .await
            .is_err()
    );
    assert!(queued_reminders(&core).await.is_empty());
}

#[test]
fn chosen_minutes_are_kept_in_order_once_each() {
    assert_eq!(
        lead_minutes(
            [60, 5, 5, -1, 0, MAX_LEAD_MINUTES, MAX_LEAD_MINUTES + 1],
            10
        ),
        [0, 5, 60, MAX_LEAD_MINUTES]
    );
    assert_eq!(lead_minutes([60, 5, 30], 2), [5, 30]);
    assert_eq!(most_reminders(None), None);
    assert_eq!(
        most_reminders(Some(CalendarConnectionKind::Microsoft)),
        Some(1)
    );
}

/// The dismissals and snoozes queued for servers, with what became of each.
async fn queued_acknowledgements(core: &Core) -> Vec<(QueuedAcknowledgement, String)> {
    core.calendar_db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT payload, state FROM pending_actions
                 WHERE kind = 'cal_acknowledge' ORDER BY id",
            )?;
            let rows = statement
                .query_map([], |row| {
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

/// The server's copy of an event once it took a queued dismissal or snooze,
/// as the calendar cycle keeps it (see
/// `crate::caldav::push::put_acknowledgement`).
async fn told_server(core: &Core, queued: QueuedAcknowledgement) {
    core.calendar_db
        .write(move |conn| {
            let row = repo::calendar::sync_row_for(conn, queued.event_id)?.unwrap();
            let ack = crate::calendar::edit::Acknowledgement {
                occurrence: (queued.occurrence != 0).then_some(queued.occurrence),
                at: queued.at,
                until: queued.until,
            };
            let raw = crate::calendar::edit::acknowledged(
                row.ical_raw.as_deref().unwrap(),
                &row.ical_uid,
                &ack,
            )
            .expect("the copy changes");
            repo::calendar::set_server_copy(conn, queued.event_id, None, &raw)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_reminder_dismissed_or_snoozed_here_goes_to_its_server_and_still_reminds_here() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 15 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\n\
                 END:VALARM\r\n";
    // Once, and every day: the snooze of an occurrence goes on the series.
    for (uid, repeats) in [
        ("once@test", ""),
        ("daily@test", "RRULE:FREQ=DAILY;COUNT=3\r\n"),
    ] {
        let raw = server_event(uid, start, &format!("{repeats}{alarm}"));
        let id = from_server(&core, 1, &format!("/cal/{uid}.ics"), raw).await;
        let occurrence = if repeats.is_empty() { 0 } else { start };
        assert_eq!(keys(&shown_at(&core, now).await.0), [(id, occurrence)]);
        let shown = ShownReminder {
            account_id: 1,
            event_id: id,
            occurrence,
        };

        // Snoozed: it goes to the server, whose copy brings it back here
        // once, then.
        core.snooze_reminder(id, occurrence).await.unwrap();
        let (snooze, state) = queued_acknowledgements(&core).await.pop().unwrap();
        assert_eq!(state, "pending", "{uid}");
        assert_eq!((snooze.event_id, snooze.occurrence), (id, occurrence));
        assert!((now..=now_ms()).contains(&snooze.at));
        assert_eq!(snooze.until, Some(snooze.at + 5 * MINUTE));
        assert_eq!(core.stale_reminders().await.unwrap(), [shown]);
        core.reminders_withdrawn(&[shown]).await.unwrap();
        told_server(&core, snooze.clone()).await;
        let back = snooze.until.unwrap() / 1000 * 1000;
        assert_eq!(
            shown_at(&core, now + MINUTE).await,
            (Vec::new(), Some(back)),
            "{uid}"
        );
        assert_eq!(keys(&shown_at(&core, back).await.0), [(id, occurrence)]);

        // Dismissed: in place of the snooze still waiting, and for good.
        core.dismiss_reminder(id, occurrence).await.unwrap();
        let queued = queued_acknowledgements(&core).await;
        let [.., (_, replaced), (dismissal, state)] = &queued[..] else {
            panic!("{queued:?}");
        };
        assert_eq!(
            (replaced.as_str(), state.as_str()),
            ("cancelled", "pending")
        );
        assert_eq!((dismissal.event_id, dismissal.until), (id, None));
        told_server(&core, dismissal.clone()).await;
        assert_eq!(core.stale_reminders().await.unwrap(), [shown]);
        core.reminders_withdrawn(&[shown]).await.unwrap();
        assert!(shown_at(&core, back + MINUTE).await.0.is_empty(), "{uid}");
    }
}

#[tokio::test]
async fn only_calendar_servers_that_keep_it_are_told() {
    let (_tmp, core) = core().await;
    edit(
        &core,
        "INSERT INTO calendar_connections (id, account_id, kind, base_url)
         VALUES (3, 1, 'google', 'https://google.test/');
         INSERT INTO calendars (id, account_id, connection_id, url, read_only)
         VALUES (3, 1, 3, 'https://google.test/cal/', 0), (4, 1, 1, 'https://dav.test/b/', 1);"
            .into(),
    )
    .await;
    let now = now();
    let start = now + 15 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n";
    let google = from_server(
        &core,
        3,
        "/google/a.ics",
        server_event("a@test", start, alarm),
    )
    .await;
    let read_only = from_server(&core, 4, "/b/b.ics", server_event("b@test", start, alarm)).await;
    let here = made_here(&core, "c@flectar-mail", start, &[]).await;
    let outlook_event = IcsEvent {
        uid: "d@test".into(),
        summary: Some("Sync".into()),
        starts_at_ms: start,
        ends_at_ms: Some(start + HOUR),
        reminder_minutes: Some(15),
        ..Default::default()
    };
    let outlook = core
        .calendar_db
        .write(move |conn| {
            upsert_remote(conn, 1, 2, "graph-d", "e", "", &outlook_event)?;
            Ok(conn.query_row(
                "SELECT id FROM calendar_events WHERE caldav_href = 'graph-d'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let mut shown = keys(&shown_at(&core, now).await.0);
    shown.sort_unstable();
    assert_eq!(
        shown,
        [(google, 0), (read_only, 0), (here, 0), (outlook, 0)]
    );
    for id in [google, read_only, here, outlook] {
        core.dismiss_reminder(id, 0).await.unwrap();
    }
    let told: Vec<i64> = queued_acknowledgements(&core)
        .await
        .into_iter()
        .map(|(queued, _)| queued.event_id)
        .collect();
    assert_eq!(told, [outlook]);
}

/// A team's members share the reminders of its calendar's events, and each
/// dismisses and snoozes them for themselves.
#[tokio::test]
async fn reminders_in_a_shared_mailbox_are_dismissed_for_the_user_alone() {
    let (_tmp, core) = core().await;
    edit(
        &core,
        "INSERT INTO calendar_connections (id, account_id, kind, base_url, remote_account_id)
         VALUES (3, 1, 'jmap', 'https://jmap.test', 'remote');
         INSERT INTO calendars (id, account_id, connection_id, url, shared_in)
         VALUES (3, 1, 3, 'team', 1), (4, 1, 3, 'own', 0);"
            .into(),
    )
    .await;
    let now = now();
    let start = now + 15 * MINUTE;
    let again = now + 6 * MINUTE;
    let alarm = "BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n";
    let snoozed = format!(
        "{alarm}ACKNOWLEDGED:{}\r\nEND:VALARM\r\nBEGIN:VALARM\r\nUID:again\r\n\
         ACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:{}\r\n\
         RELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n",
        fmt_utc(now),
        fmt_utc(again),
    );
    let team = from_server(&core, 3, "e1", server_event("a@test", start, &snoozed)).await;
    let elsewhere = from_server(&core, 4, "e2", server_event("b@test", start, &snoozed)).await;
    let due = server_event("c@test", start, &format!("{alarm}END:VALARM\r\n"));
    let own = from_server(&core, 4, "e3", due).await;

    // Another member's snooze says nothing to the user, who has their own on
    // another device in a calendar of theirs.
    let mut shown = keys(&shown_at(&core, now).await.0);
    shown.sort_unstable();
    assert_eq!(shown, [(team, 0), (own, 0)]);
    // Nor do the other members hear of the user's.
    core.snooze_reminder(team, 0).await.unwrap();
    for id in [team, own] {
        core.dismiss_reminder(id, 0).await.unwrap();
    }
    let told: Vec<i64> = queued_acknowledgements(&core)
        .await
        .into_iter()
        .map(|(queued, _)| queued.event_id)
        .collect();
    assert_eq!(told, [own]);
    assert_eq!(keys(&shown_at(&core, again).await.0), [(elsewhere, 0)]);
}

#[tokio::test]
async fn outlook_is_asked_only_of_reminders_it_may_have_dismissed_or_snoozed_elsewhere() {
    let (_tmp, core) = core().await;
    let now = now();
    let start = now + 10 * MINUTE;
    let week = 7 * 24 * HOUR;
    let event = |uid: &str, at: i64, all_day: bool| IcsEvent {
        uid: uid.into(),
        summary: Some("Sync".into()),
        starts_at_ms: at,
        ends_at_ms: Some(at + HOUR),
        all_day,
        reminder_minutes: Some(15),
        ..Default::default()
    };
    let events = [
        ("graph-week-1", event("week-1", start, false)),
        ("graph-week-2", event("week-2", start + week, false)),
        ("graph-lunch", event("lunch", start, false)),
        ("graph-holiday", event("holiday", start, true)),
    ];
    let ids: HashMap<String, i64> = core
        .calendar_db
        .write(move |conn| {
            for (href, event) in &events {
                upsert_remote(conn, 1, 2, href, "e", "", event)?;
            }
            for href in ["graph-week-1", "graph-week-2"] {
                repo::calendar::set_series_master(conn, 2, href, "graph-series", "series@x")?;
            }
            let mut statement = conn.prepare("SELECT caldav_href, id FROM calendar_events")?;
            let ids = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(ids)
        })
        .await
        .unwrap();
    let alarm = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n";
    let dav = from_server(&core, 1, "/cal/a.ics", server_event("a@test", start, alarm)).await;
    let (week_1, lunch, holiday) = (
        ids["graph-week-1"],
        ids["graph-lunch"],
        ids["graph-holiday"],
    );
    let on_screen = move |event_id: i64| ReminderState {
        event_id,
        occurrence: 0,
        account_id: 1,
        due_at: start - 15 * MINUTE,
        ends_at: start + HOUR,
        shown_at: Some(now - 5 * MINUTE),
        next_at: None,
        dismissed_at: None,
        withdrawn_at: None,
    };
    core.calendar_db
        .write(move |conn| {
            for id in [week_1, lunch, holiday, dav] {
                repo::event_reminders::record(conn, &on_screen(id))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let asked = |account_id: i64| {
        core.calendar_db
            .read(move |conn| repo::event_reminders::outlook_reminders(conn, account_id, now_ms()))
    };

    let reminders = asked(1).await.unwrap();
    let expected = [
        repo::event_reminders::OutlookReminder {
            state: on_screen(week_1),
            connection_id: 2,
            calendar_id: 2,
            calendar: "graph-calendar".into(),
            event: "graph-week-1".into(),
            series: Some("graph-series".into()),
            next_in_series: Some(start + week - 15 * MINUTE),
        },
        repo::event_reminders::OutlookReminder {
            state: on_screen(lunch),
            connection_id: 2,
            calendar_id: 2,
            calendar: "graph-calendar".into(),
            event: "graph-lunch".into(),
            series: None,
            next_in_series: None,
        },
    ];
    assert_eq!(reminders, expected, "not all-day, CalDAV or another's");
    assert!(asked(2).await.unwrap().is_empty());

    // Snoozed here, which Outlook doesn't have yet, and then has.
    core.snooze_reminder(lunch, 0).await.unwrap();
    let events: Vec<i64> = asked(1)
        .await
        .unwrap()
        .iter()
        .map(|reminder| reminder.state.event_id)
        .collect();
    assert_eq!(events, [week_1]);
    edit(
        &core,
        "UPDATE pending_actions SET state = 'done' WHERE kind = 'cal_acknowledge'".into(),
    )
    .await;
    let snoozed = asked(1)
        .await
        .unwrap()
        .into_iter()
        .find(|reminder| reminder.state.event_id == lunch)
        .unwrap();
    assert!(snoozed.state.dismissed_at.is_some() && snoozed.state.next_at > Some(now_ms()));

    // Dismissed elsewhere: it comes down here, unless it changed here since.
    let seen = on_screen(week_1);
    let followed = core
        .calendar_db
        .write(move |conn| {
            Ok((
                repo::event_reminders::follow(conn, &seen, now, None)?,
                repo::event_reminders::follow(conn, &seen, now, Some(now + HOUR))?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(followed, (true, false));
    assert!(
        core.stale_reminders()
            .await
            .unwrap()
            .contains(&ShownReminder {
                account_id: 1,
                event_id: week_1,
                occurrence: 0,
            })
    );
    let events: Vec<i64> = asked(1)
        .await
        .unwrap()
        .iter()
        .map(|reminder| reminder.state.event_id)
        .collect();
    assert_eq!(events, [lunch]);
}
