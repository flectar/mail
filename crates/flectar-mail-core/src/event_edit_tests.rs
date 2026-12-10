use super::{answers_to_send_up, guests_to_tell};
use crate::caldav::discovery::Scheduling;
use crate::caldav::{DavResponse, Transport};
use crate::config::Paths;
use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::models::{Address, CalendarEvent, CreateEventArgs, UpdateEventArgs};
use crate::{Core, calendar};

const EVENT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
    UID:appointment@calendar.example\r\nSUMMARY:Appointment\r\n\
    DTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\n\
    ORGANIZER;CN=Owner;SCHEDULE-AGENT=SERVER:mailto:owner@calendar.example\r\n\
    ATTENDEE;CN=Guest;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:guest@calendar.example\r\n\
    CATEGORIES:Private\r\nX-OTHER-CLIENT:keep this\r\n\
    BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n\
    END:VEVENT\r\nEND:VCALENDAR\r\n";

#[tokio::test]
async fn reminder_only_editor_saves_are_private_for_events_and_occurrences() {
    use calendar::editor::EventEditorPatch;
    for repeating in [false, true] {
        let raw = if repeating {
            meeting().replace(
                "SUMMARY:Appointment",
                "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
            )
        } else {
            meeting()
        };
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        let snapshot = core
            .calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                Ok((row.sequence, row.ical_raw, row.edited))
            })
            .await
            .unwrap();
        let mut saved = edit(&before);
        saved.summary = before.summary.clone().unwrap_or_default();
        saved.starts_at = before.starts_at;
        saved.ends_at = before.ends_at;
        saved.occurrence = before.recurrence_id;
        saved.notify = true;
        core.update_event_with_details(
            saved,
            EventEditorPatch {
                reminders: Some(vec![5, 45]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            mailed(&core).await.is_empty(),
            "a private alarm sends no invitation"
        );
        assert_eq!(
            core.event_reminder_choice(id, before.recurrence_id)
                .await
                .unwrap()
                .minutes,
            vec![5, 45]
        );
        core.calendar_db
            .read(move |conn| {
                let after = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!((after.sequence, after.ical_raw, after.edited), snapshot);
                assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
                let actions: Vec<String> = conn
                    .prepare("SELECT kind FROM pending_actions WHERE state = 'pending'")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(actions, vec![crate::caldav::task::REMINDERS_KIND]);
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn reminder_only_save_rolls_back_if_its_sync_action_cannot_be_queued() {
    let (_temp, core, id) = core(&meeting()).await;
    let before = listed(&core, id).await;
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_reminder_queue BEFORE INSERT ON pending_actions
                 WHEN NEW.kind = 'cal_reminders'
                 BEGIN SELECT RAISE(FAIL, 'test reminder queue unavailable'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut args = edit(&before);
    args.summary = before.summary.clone().unwrap();
    args.starts_at = before.starts_at;
    args.ends_at = before.ends_at;
    args.notify = true;
    let patch = calendar::editor::EventEditorPatch {
        reminders: Some(vec![5, 45]),
        ..Default::default()
    };
    let failed = core
        .update_event_with_details(args.clone(), patch.clone())
        .await;
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("reminder queue unavailable")
    );
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15]
    );
    assert!(mailed(&core).await.is_empty());
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!(row.sequence, 0);
            assert!(row.edited.is_empty());
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    core.calendar_db
        .write(|conn| {
            conn.execute_batch("DROP TRIGGER reject_reminder_queue")?;
            Ok(())
        })
        .await
        .unwrap();
    core.update_event_with_details(args, patch).await.unwrap();
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![5, 45]
    );
    assert!(
        mailed(&core).await.is_empty(),
        "retrying a private save still does not notify guests"
    );
}

#[tokio::test]
async fn reminder_only_provider_limit_errors_preserve_existing_choices_and_public_fields() {
    let (_temp, core, id) = core(&meeting()).await;
    core.calendar_db
        .write(move |conn| {
            conn.execute("UPDATE calendar_connections SET kind = 'microsoft'", [])?;
            conn.execute(
                "UPDATE calendar_events SET is_local = 1 WHERE id = ?1",
                [id],
            )?;
            repo::event_reminders::choose(conn, id, &[15])?;
            Ok(())
        })
        .await
        .unwrap();
    let before = listed(&core, id).await;
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15]
    );
    let mut args = edit(&before);
    args.summary = before.summary.clone().unwrap();
    args.starts_at = before.starts_at;
    args.ends_at = before.ends_at;
    args.notify = true;
    let error = core
        .update_event_with_details(
            args,
            calendar::editor::EventEditorPatch {
                reminders: Some(vec![5, 45]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 1 reminders"));
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15]
    );
    assert!(mailed(&core).await.is_empty());
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!(row.sequence, 0);
            assert!(row.edited.is_empty());
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn invitations_strip_real_private_alarms_without_erasing_the_stored_copy() {
    let raw = meeting().replace("DESCRIPTION:Reminder", "DESCRIPTION:PRIVATE-ALARM-FIXTURE");
    let (_temp, core, id) = core(&raw).await;
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET auto_schedule = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    core.calendar_db
        .read(move |conn| {
            let raw = repo::calendar::sync_row_for(conn, id)?
                .unwrap()
                .ical_raw
                .unwrap();
            assert!(raw.contains("BEGIN:VALARM") && raw.contains("PRIVATE-ALARM-FIXTURE"));
            Ok(())
        })
        .await
        .unwrap();
    let before = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&before)
    })
    .await
    .unwrap();
    let sent = mailed(&core).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].2.contains("METHOD:REQUEST"));
    assert!(!sent[0].2.contains("BEGIN:VALARM"));
    assert!(!sent[0].2.contains("PRIVATE-ALARM-FIXTURE"));
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let raw = crate::caldav::push::build_put_body(&row, None);
            assert!(raw.contains("BEGIN:VALARM") && raw.contains("PRIVATE-ALARM-FIXTURE"));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn category_suggestions_do_not_leak_between_calendars_or_accounts() {
    let (_temp, core, _id) = core(EVENT).await;
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (2, 1, 1, 'https://dav.calendar.example/other/');
                 INSERT INTO calendar_connections (id, account_id, kind, base_url)
                 VALUES (2, 2, 'generic', 'https://other.example/');
                 INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (3, 2, 2, 'https://other.example/cal/');",
            )?;
            for (account, calendar_id, uid, category) in [
                (1, Some(1), "second", "Work"),
                (1, Some(2), "other-calendar", "Other calendar"),
                (2, Some(3), "other-account", "Other account"),
                (0, None, "local", "Local"),
            ] {
                let raw = EVENT
                    .replace("appointment@calendar.example", uid)
                    .replace("CATEGORIES:Private", &format!("CATEGORIES:{category}"));
                let event = calendar::parse_ics(&raw).remove(0);
                let id = repo::calendar::insert_local(
                    conn,
                    account,
                    calendar_id,
                    uid,
                    "Category fixture",
                    None,
                    None,
                    None,
                    "",
                    &[],
                    event.starts_at_ms,
                    event.ends_at_ms.unwrap(),
                    false,
                )?;
                repo::calendar::set_ical_raw(conn, id, &raw)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        core.event_category_suggestions(1, Some(1)).await.unwrap(),
        vec!["Private", "Work"]
    );
    assert_eq!(
        core.event_category_suggestions(1, Some(2)).await.unwrap(),
        vec!["Other calendar"]
    );
    assert_eq!(
        core.event_category_suggestions(0, None).await.unwrap(),
        vec!["Local"]
    );
    assert!(
        core.event_category_suggestions(2, Some(1))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn editing_a_new_series_keeps_its_named_clock_across_daylight_saving() {
    use chrono::{Local, TimeZone};
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 3, 22, 9, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let made = core
        .create_event_with_details(
            CreateEventArgs {
                account_id: 0,
                calendar_id: None,
                summary: "Weekly plan".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: start,
                ends_at: start + 3_600_000,
                all_day: false,
                attendees: vec![],
            },
            calendar::editor::EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let next_day = start + 86_400_000;
    core.update_event(UpdateEventArgs {
        event_id: made.id,
        summary: "Weekly plan".into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: next_day,
        ends_at: Some(next_day + 3_600_000),
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: None,
        series: true,
    })
    .await
    .unwrap();
    let events = core
        .list_events(start - 1, start + 24 * 86_400_000)
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    for event in events {
        assert_eq!(
            Local
                .timestamp_millis_opt(event.starts_at)
                .single()
                .unwrap()
                .format("%H:%M")
                .to_string(),
            "09:00"
        );
    }
    let id = made.id;
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let raw = crate::caldav::push::build_put_body(&row, None);
            if raw.contains("DTSTART;TZID=") {
                assert!(raw.contains("BEGIN:VTIMEZONE"), "{raw}");
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[test]
fn unavailable_device_zone_rejects_repeating_creation_without_leaving_a_partial_event() {
    const CHILD: &str = "FLECTAR_TEST_UNAVAILABLE_CALENDAR_ZONE";
    if std::env::var_os(CHILD).is_none() {
        // TZ is process-wide. Exercise the real environment lookup without
        // changing it underneath other calendar tests running in parallel.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "event_edit::tests::unavailable_device_zone_rejects_repeating_creation_without_leaving_a_partial_event",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("TZ", "Missing/CalendarZone")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
                .await
                .unwrap();
            let args = CreateEventArgs {
                account_id: 0,
                calendar_id: None,
                summary: "Must not partly save".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: 1_797_000_000_000,
                ends_at: 1_797_003_600_000,
                all_day: false,
                attendees: vec![],
            };
            let failed = core
                .create_event_with_details(
                    args.clone(),
                    calendar::editor::EventEditorPatch {
                        categories: Some(vec!["Must not partly save".into()]),
                        rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                        reminders: Some(vec![60]),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                failed
                    .to_string()
                    .contains("local time zone is unavailable")
            );
            core.calendar_db
                .read(|conn| {
                    assert_eq!(
                        conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |row| row
                            .get::<_, i64>(0))?,
                        0
                    );
                    assert_eq!(
                        conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                            .get::<_, i64>(0))?,
                        0
                    );
                    Ok(())
                })
                .await
                .unwrap();
            // A non-repeating event does not require guessing a recurrence
            // clock and remains usable while the device zone is unavailable.
            core.create_event(args).await.unwrap();
        });
}

#[tokio::test]
async fn microsoft_occurrence_edits_wait_even_before_the_master_is_uploaded() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, id) = core(&raw).await;
    core.calendar_db
        .write(move |conn| {
            conn.execute("UPDATE calendar_connections SET kind = 'microsoft'", [])?;
            conn.execute(
                "UPDATE calendar_events SET is_local = 1, caldav_href = NULL WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let occurrence = listed(&core, id).await;
    let original = occurrence.recurrence_id.unwrap();
    core.update_event_with_details(
        UpdateEventArgs {
            occurrence: Some(original),
            ..edit(&occurrence)
        },
        calendar::editor::EventEditorPatch {
            categories: Some(vec!["Only this instance".into()]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    core.calendar_db
        .read(move |conn| {
            let payload: String = conn.query_row(
                "SELECT payload FROM pending_actions WHERE kind = ?1 AND state = 'pending'",
                [crate::caldav::task::OCCURRENCE_KIND],
                |row| row.get(0),
            )?;
            let queued: crate::caldav::task::QueuedOccurrence = serde_json::from_str(&payload)?;
            assert_eq!(queued.event_id, id);
            assert_eq!(queued.occurrence, original);
            let change = queued.change.unwrap();
            assert_eq!(change.summary.as_deref(), Some("Moved appointment"));
            assert_eq!(
                change.editor.unwrap().categories,
                Some(vec!["Only this instance".into()])
            );
            assert!(
                repo::calendar::sync_row_for(conn, id)?
                    .unwrap()
                    .caldav_href
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn graph_instance_metadata_is_the_editor_baseline_and_queue_errors_roll_back() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nDESCRIPTION:Master body\r\n\
         X-ALT-DESC;FMTTYPE=text/html:<p><b>Master body</b></p>\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, id) = core(&raw).await;
    let original = calendar::parse_dt("20261211T090000Z").unwrap().0;
    core.calendar_db
        .write(move |conn| {
            conn.execute("UPDATE calendar_connections SET kind = 'microsoft'", [])?;
            conn.execute(
                "UPDATE calendar_events SET is_local = 1, caldav_href = 'created-master' WHERE id = ?1",
                [id],
            )?;
            repo::event_reminders::choose(conn, id, &[15])?;
            let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:instance@graph\r\n\
                DTSTART:20261211T090000Z\r\nDTEND:20261211T100000Z\r\n\
                RECURRENCE-ID:20261211T090000Z\r\nSUMMARY:Instance title\r\n\
                DESCRIPTION:Instance body\r\nX-ALT-DESC;FMTTYPE=text/html:<p><i>Instance body</i></p>\r\n\
                CATEGORIES:Instance category\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
            let event = calendar::parse_ics(raw).remove(0);
            repo::calendar::upsert_remote(conn, 1, 1, "graph-instance", "etag", raw, &event)?;
            repo::calendar::set_series_master(conn, 1, "graph-instance", "created-master", "appointment@calendar.example")?;
            conn.execute_batch(
                "CREATE TRIGGER reject_occurrence_queue BEFORE INSERT ON pending_actions
                 WHEN NEW.kind = 'cal_occurrence'
                 BEGIN SELECT RAISE(FAIL, 'test occurrence queue unavailable'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = listed(&core, id).await;
    assert_eq!(before.summary.as_deref(), Some("Instance title"));
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15],
        "the rollback fixture starts with a real saved reminder choice"
    );
    let details = core.event_editor_details(id, Some(original)).await.unwrap();
    assert_eq!(details.categories, vec!["Instance category"]);
    assert!(details.html.unwrap().contains("<i>Instance body</i>"));
    let mut args = edit(&before);
    args.summary = before.summary.clone().unwrap();
    args.description = before.description.clone();
    args.starts_at = before.starts_at;
    args.ends_at = before.ends_at;
    args.occurrence = Some(original);
    let patch = calendar::editor::EventEditorPatch {
        categories: Some(vec!["Pending category".into()]),
        reminders: Some(vec![30]),
        ..Default::default()
    };
    let failed = core
        .update_event_with_details(args.clone(), patch.clone())
        .await;
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("occurrence queue unavailable")
    );
    let details = core.event_editor_details(id, Some(original)).await.unwrap();
    assert_eq!(details.categories, vec!["Instance category"]);
    assert!(details.html.unwrap().contains("<i>Instance body</i>"));
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15]
    );
    core.calendar_db
        .write(|conn| {
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            conn.execute_batch("DROP TRIGGER reject_occurrence_queue")?;
            Ok(())
        })
        .await
        .unwrap();
    core.update_event_with_details(args, patch).await.unwrap();
    let details = core.event_editor_details(id, Some(original)).await.unwrap();
    assert_eq!(details.categories, vec!["Pending category"]);
    assert!(details.html.unwrap().contains("<i>Instance body</i>"));
    assert_eq!(
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories,
        vec!["Private"]
    );
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![30]
    );
    assert!(mailed(&core).await.is_empty());
}

#[tokio::test]
async fn switching_event_mode_rejects_an_unchanged_incompatible_until_atomically() {
    let timed = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;UNTIL=20261220T090000Z",
    );
    let all_day = timed
        .replace("DTSTART:20261210T090000Z", "DTSTART;VALUE=DATE:20261210")
        .replace("DTEND:20261210T100000Z", "DTEND;VALUE=DATE:20261211")
        .replace("UNTIL=20261220T090000Z", "UNTIL=20261220");
    for raw in [timed, all_day] {
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        let snapshot = core
            .calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                Ok((
                    row.sequence,
                    row.ical_raw,
                    row.event.all_day,
                    row.event.summary,
                ))
            })
            .await
            .unwrap();
        let mut saved = edit(&before);
        saved.occurrence = None;
        saved.series = true;
        saved.all_day = !before.all_day;
        saved.starts_at = calendar::parse_dt(if saved.all_day {
            "20261210"
        } else {
            "20261210T090000Z"
        })
        .unwrap()
        .0;
        saved.ends_at = Some(saved.starts_at + if saved.all_day { 86_400_000 } else { 3_600_000 });
        let patch = calendar::editor::EventEditorPatch {
            categories: Some(vec!["Must not partly save".into()]),
            reminders: Some(vec![60]),
            ..Default::default()
        };
        assert!(
            core.update_event_with_details(saved.clone(), patch.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("repeat end")
        );
        core.calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(
                    (
                        row.sequence,
                        row.ical_raw,
                        row.event.all_day,
                        row.event.summary
                    ),
                    snapshot
                );
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            core.event_editor_details(id, None)
                .await
                .unwrap()
                .categories,
            vec!["Private"]
        );
        assert_eq!(
            core.event_reminder_choice(id, None).await.unwrap().minutes,
            vec![15]
        );
        let rule = if saved.all_day {
            "FREQ=DAILY;UNTIL=20261220"
        } else {
            "FREQ=DAILY;UNTIL=20261220T090000Z"
        };
        let changed = core
            .update_event_with_details(
                saved,
                calendar::editor::EventEditorPatch {
                    rrule: Some(rule.into()),
                    ..patch
                },
            )
            .await
            .unwrap();
        assert_ne!(changed.all_day, before.all_day);
        assert_eq!(
            core.event_editor_details(id, None)
                .await
                .unwrap()
                .rrule
                .as_deref(),
            Some(rule)
        );
    }
}

#[tokio::test]
async fn series_html_updates_only_occurrences_that_inherit_both_description_forms() {
    for own_html in ["<p><b>Series body</b></p>", "<p><u>Own body</u></p>"] {
        let master = EVENT.replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nDESCRIPTION:Series body\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<p><b>Series body</b></p>\r\n\
             RRULE:FREQ=DAILY;COUNT=3",
        );
        let overrides = format!(
            "BEGIN:VEVENT\r\nUID:appointment@calendar.example\r\n\
             RECURRENCE-ID:20261211T090000Z\r\nDTSTART:20261211T090000Z\r\n\
             DTEND:20261211T100000Z\r\nSUMMARY:Appointment\r\nDESCRIPTION:Own body\r\n\
             X-ALT-DESC;FMTTYPE=text/html:{own_html}\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:appointment@calendar.example\r\n\
             RECURRENCE-ID:20261212T090000Z\r\nDTSTART:20261212T090000Z\r\n\
             DTEND:20261212T100000Z\r\nSUMMARY:Appointment\r\nDESCRIPTION:Series body\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<p><b>Series body</b></p>\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let raw = master.replace("END:VCALENDAR\r\n", &overrides);
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        let mut saved = edit(&before);
        saved.summary = before.summary.clone().unwrap_or_default();
        saved.starts_at = before.starts_at;
        saved.ends_at = before.ends_at;
        saved.description = Some("New series body".into());
        saved.occurrence = None;
        saved.series = true;
        core.update_event_with_details(
            saved,
            calendar::editor::EventEditorPatch {
                html: Some("<p><b>New series body</b></p>".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let own = calendar::parse_dt("20261211T090000Z").unwrap().0;
        let inherited = calendar::parse_dt("20261212T090000Z").unwrap().0;
        let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
        assert_eq!(
            events
                .iter()
                .find(|event| event.recurrence_id == Some(own))
                .unwrap()
                .description
                .as_deref(),
            Some("Own body")
        );
        assert_eq!(
            events
                .iter()
                .find(|event| event.recurrence_id == Some(inherited))
                .unwrap()
                .description
                .as_deref(),
            Some("New series body")
        );
        let details = core.event_editor_details(id, Some(own)).await.unwrap();
        if own_html.contains("Own body") {
            assert!(details.html.unwrap().contains("Own body"));
        } else {
            assert!(
                details.html.is_none(),
                "stale series HTML cannot replace an occurrence's plain text"
            );
        }
        assert!(
            core.event_editor_details(id, Some(inherited))
                .await
                .unwrap()
                .html
                .unwrap()
                .contains("New series body")
        );
    }
}

#[tokio::test]
async fn full_editor_metadata_round_trips_and_can_be_cleared() {
    use calendar::editor::EventEditorPatch;
    let (_temp, core, id) = core(EVENT).await;
    let before = listed(&core, id).await;
    let patch = EventEditorPatch {
        categories: Some(vec!["Team, private".into(), "Ærinder".into()]),
        html: Some("<p><b>Agenda</b> <span style=\"color:#b91c1c\">red</span></p>".into()),
        rrule: Some("FREQ=WEEKLY;COUNT=4".into()),
        reminders: Some(vec![5, 60]),
    };
    core.update_event_with_details(edit(&before), patch.clone())
        .await
        .unwrap();
    let details = core.event_editor_details(id, None).await.unwrap();
    assert_eq!(details.categories, patch.categories.unwrap());
    assert_eq!(details.rrule.as_deref(), Some("FREQ=WEEKLY;COUNT=4"));
    let html = details.html.unwrap();
    assert!(
        html.contains("<b>Agenda</b>") && html.contains("color:#b91c1c"),
        "{html}"
    );
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![5, 60]
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let raw = crate::caldav::push::build_put_body(&row, None);
            assert!(raw.contains("X-OTHER-CLIENT:keep this"));
            assert!(raw.contains("X-ALT-DESC;FMTTYPE=text/html:"));
            assert!(row.edited.any(
                repo::calendar::EditedFields::CATEGORIES | repo::calendar::EditedFields::RECURRENCE
            ));
            Ok(())
        })
        .await
        .unwrap();
    let now = core
        .calendar_db
        .read(move |conn| repo::calendar::get(conn, id))
        .await
        .unwrap()
        .unwrap();
    let mut args = edit(&now);
    args.starts_at = now.starts_at;
    args.ends_at = now.ends_at;
    core.update_event_with_details(
        args,
        EventEditorPatch {
            categories: Some(vec![]),
            html: Some(String::new()),
            rrule: Some(String::new()),
            reminders: Some(vec![]),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        core.event_editor_details(id, None).await.unwrap(),
        Default::default()
    );
    assert!(
        core.event_reminder_choice(id, None)
            .await
            .unwrap()
            .minutes
            .is_empty()
    );
}

#[tokio::test]
async fn editor_saves_are_atomic_and_untouched_metadata_stays_untouched() {
    use calendar::editor::EventEditorPatch;
    let (_temp, core, id) = core(EVENT).await;
    let before = listed(&core, id).await;
    let result = core
        .update_event_with_details(
            edit(&before),
            EventEditorPatch {
                rrule: Some("FREQ=DAILY;UNTIL=20200101".into()),
                categories: Some(vec!["Must not save".into()]),
                reminders: Some(vec![60]),
                ..Default::default()
            },
        )
        .await;
    assert!(result.is_err());
    let after = listed(&core, id).await;
    assert_eq!(after.summary, before.summary);
    assert_eq!(after.starts_at, before.starts_at);
    assert_eq!(
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories,
        vec!["Private"]
    );
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![15]
    );
    core.update_event(edit(&before)).await.unwrap();
    assert_eq!(
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories,
        vec!["Private"]
    );
}

#[tokio::test]
async fn occurrence_metadata_and_buffered_reminders_keep_the_series() {
    use calendar::editor::EventEditorPatch;
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "RRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Appointment",
    );
    let (_temp, core, id) = core(&raw).await;
    let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
    let occurrence = events.iter().find(|e| e.id == id).unwrap();
    let original = occurrence.recurrence_id.unwrap();
    let mut args = edit(occurrence);
    args.occurrence = Some(original);
    core.update_event_with_details(
        args,
        EventEditorPatch {
            categories: Some(vec!["Only this day".into()]),
            html: Some("<p><i>Only this day</i></p>".into()),
            reminders: Some(vec![30]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        core.event_editor_details(id, Some(original))
            .await
            .unwrap()
            .categories,
        vec!["Only this day"]
    );
    assert_eq!(
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories,
        vec!["Private"]
    );
    assert_eq!(
        core.event_reminder_choice(id, None).await.unwrap().minutes,
        vec![30]
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!(row.event.rrule.as_deref(), Some("FREQ=DAILY;COUNT=3"));
            assert!(row.ical_raw.unwrap().contains("RECURRENCE-ID:"));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn local_creation_keeps_all_editor_fields_and_expands_the_rule() {
    use calendar::editor::EventEditorPatch;
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let event = core
        .create_event_with_details(
            CreateEventArgs {
                account_id: 0,
                calendar_id: None,
                summary: "Workshop".into(),
                description: Some("Agenda".into()),
                location: Some("Room 4".into()),
                join_url: None,
                starts_at: 1_797_000_000_000,
                ends_at: 1_797_003_600_000,
                all_day: false,
                attendees: vec![],
            },
            EventEditorPatch {
                categories: Some(vec!["Work".into()]),
                html: Some("<p><b>Agenda</b></p>".into()),
                rrule: Some("FREQ=DAILY;COUNT=3".into()),
                reminders: Some(vec![5, 15]),
            },
        )
        .await
        .unwrap();
    assert_eq!(event.rrule.as_deref(), Some("FREQ=DAILY;COUNT=3"));
    assert_eq!(
        core.event_editor_details(event.id, None)
            .await
            .unwrap()
            .categories,
        vec!["Work"]
    );
    assert_eq!(
        core.event_reminder_choice(event.id, None)
            .await
            .unwrap()
            .minutes,
        vec![5, 15]
    );
    let events = core
        .list_events(event.starts_at - 1, event.starts_at + 4 * 86_400_000)
        .await
        .unwrap();
    assert_eq!(events.iter().filter(|e| e.id == event.id).count(), 3);
}

#[tokio::test]
async fn outlook_provider_limits_reject_the_whole_editor_save() {
    let (_temp, core, _id) = core(EVENT).await;
    core.calendar_db
        .write(|conn| {
            conn.execute(
                "UPDATE calendar_connections SET kind = 'microsoft' WHERE id = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let args = CreateEventArgs {
        account_id: 1,
        calendar_id: Some(1),
        summary: "Outlook".into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: 1_797_000_000_000,
        ends_at: 1_797_003_600_000,
        all_day: false,
        attendees: vec![],
    };
    let failed = core
        .create_event_with_details(
            args,
            calendar::editor::EventEditorPatch {
                categories: Some(vec!["Must not save".into()]),
                reminders: Some(vec![5, 60]),
                ..Default::default()
            },
        )
        .await;
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("at most 1 reminders")
    );
    core.calendar_db
        .read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM calendar_events WHERE summary = 'Outlook'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
            Ok(())
        })
        .await
        .unwrap();
}

async fn core(raw: &str) -> (tempfile::TempDir, Core, i64) {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            conn.execute(
                "UPDATE accounts SET email = 'owner@calendar.example' WHERE id = 1",
                [],
            )?;
            let account = repo::accounts::get_config(conn, 1)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &account)
        })
        .await
        .unwrap();
    let raw = raw.to_owned();
    let id = core
        .calendar_db
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections
                     (id, account_id, kind, base_url,
                      auto_schedule, schedule_addresses, schedule_checked_at)
                 VALUES (1, 1, 'generic', 'https://dav.calendar.example/',
                         1, '[\"owner@calendar.example\"]', 1);
                 INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (1, 1, 1, 'https://dav.calendar.example/cal/');",
            )?;
            let event = calendar::parse_ics(&raw).remove(0);
            repo::calendar::upsert_remote(
                conn,
                1,
                1,
                "/cal/existing.ics",
                "\"before\"",
                &raw,
                &event,
            )?;
            Ok(repo::calendar::list_range(conn, 0, i64::MAX)?[0].id)
        })
        .await
        .unwrap();
    (temp, core, id)
}

async fn listed(core: &Core, id: i64) -> CalendarEvent {
    core.list_events(0, 2_000_000_000_000)
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.id == id)
        .unwrap()
}

fn edit(event: &CalendarEvent) -> UpdateEventArgs {
    UpdateEventArgs {
        event_id: event.id,
        summary: "Moved appointment".into(),
        description: event.description.clone(),
        location: event.location.clone(),
        join_url: event.join_url.clone(),
        starts_at: event.starts_at + 3_600_000,
        ends_at: event.ends_at.map(|end| end + 3_600_000),
        all_day: event.all_day,
        attendees: event
            .attendees
            .iter()
            .map(|guest| Address {
                name: guest.name.clone(),
                email: guest.email.clone(),
            })
            .collect(),
        notify: false,
        occurrence: None,
        series: false,
    }
}

struct ExistingResourcePut;

#[async_trait::async_trait]
impl Transport for ExistingResourcePut {
    async fn request(
        &self,
        method: &str,
        url: &str,
        _depth: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse> {
        assert_eq!(method, "PUT");
        assert_eq!(url, "https://dav.calendar.example/cal/existing.ics");
        assert_eq!(headers, &[("If-Match", "\"before\"")]);
        let body = body.unwrap();
        for kept in [
            "UID:appointment@calendar.example",
            "ORGANIZER;CN=Owner;SCHEDULE-AGENT=SERVER:mailto:owner@calendar.example",
            "ATTENDEE;CN=Guest;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:guest@calendar.example",
            "CATEGORIES:Private",
            "X-OTHER-CLIENT:keep this",
            "BEGIN:VALARM",
            "TRIGGER:-PT15M",
        ] {
            // Content lines may be folded at 74 octets.
            assert!(body.replace("\r\n ", "").contains(kept), "{body}");
        }
        assert!(body.contains("SUMMARY:Moved appointment"), "{body}");
        assert!(body.contains("DTSTART:20261210T100000Z"), "{body}");
        assert!(!body.contains("SCHEDULE-AGENT=CLIENT"), "{body}");
        Ok(DavResponse {
            status: 204,
            etag: Some("\"after\"".into()),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn existing_own_caldav_event_edits_and_puts_the_same_resource() {
    let (_temp, core, id) = core(EVENT).await;
    let event = listed(&core, id).await;
    assert!(!event.is_local);
    assert!(event.editable);
    core.update_event(edit(&event)).await.unwrap();
    let routes = core
        .calendar_db
        .read(|conn| crate::caldav::route::pending(conn, 1, &[], &OwnAddresses::default()))
        .await
        .unwrap();
    assert_eq!(routes.pushes[&1].len(), 1);
    assert!(
        crate::caldav::push::push_routed(
            &core.calendar_db,
            &core.bus,
            &ExistingResourcePut,
            1,
            "owner@calendar.example",
            &routes.pushes[&1],
        )
        .await
        .unwrap()
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!(row.etag.as_deref(), Some("\"after\""));
            assert_eq!(row.caldav_href.as_deref(), Some("/cal/existing.ics"));
            assert!(!row.event.is_local);
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            assert_eq!(repo::calendar::list_range(conn, 0, i64::MAX)?.len(), 1);
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        listed(&core, id).await.editable,
        "still editable after sync"
    );
}

#[tokio::test]
async fn organizer_without_guests_and_verified_aliases_are_recognized() {
    let raw = EVENT
        .lines()
        .filter(|line| !line.starts_with("ATTENDEE"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let (_temp, core, id) = core(&raw).await;
    assert!(listed(&core, id).await.editable);
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET organizer = 'ALIAS@calendar.example' WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(!listed(&core, id).await.editable);
    core.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO sender_identities (account_id, email, verification_status)
                 VALUES (1, 'alias@calendar.example', 'accepted')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let event = listed(&core, id).await;
    assert!(event.editable);
    core.update_event(edit(&event)).await.unwrap();
}

#[tokio::test]
async fn personal_appointment_without_organizer_is_editable() {
    let raw = EVENT
        .lines()
        .filter(|line| !line.starts_with("ORGANIZER") && !line.starts_with("ATTENDEE"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let (_temp, core, id) = core(&raw).await;
    let event = listed(&core, id).await;
    assert!(event.editable);
    core.update_event(edit(&event)).await.unwrap();
}

#[tokio::test]
async fn invitations_and_unwritable_calendars_reject_edits_without_dirtying() {
    for sql in [
        "UPDATE calendar_events SET organizer = 'other@calendar.example'",
        "UPDATE calendar_events SET organizer = NULL",
        "UPDATE calendars SET read_only = 1",
        "UPDATE calendars SET enabled = 0",
        "UPDATE calendar_connections SET kind = 'microsoft'",
        "UPDATE calendar_events SET calendar_id = NULL",
        // A meeting in another's calendar, a cancelled one, and one whose
        // server's scheduling isn't known yet.
        "UPDATE calendars SET shared_in = 1",
        "UPDATE calendar_events SET status = 'CANCELLED'",
        "UPDATE calendar_connections SET schedule_checked_at = NULL",
    ] {
        let (_temp, core, id) = core(EVENT).await;
        let event = listed(&core, id).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            core.list_events(0, 2_000_000_000_000)
                .await
                .unwrap()
                .iter()
                .all(|event| event.id != id || !event.editable),
            "{sql}"
        );
        assert!(core.update_event(edit(&event)).await.is_err(), "{sql}");
        core.calendar_db
            .read(|conn| {
                assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn locally_created_events_remain_editable() {
    let (_temp, core, _) = core(EVENT).await;
    let event = core
        .create_event(CreateEventArgs {
            account_id: 0,
            calendar_id: None,
            summary: "Local appointment".into(),
            description: None,
            location: None,
            join_url: None,
            starts_at: 1_000,
            ends_at: 3_601_000,
            all_day: false,
            attendees: Vec::new(),
        })
        .await
        .unwrap();
    assert!(listed(&core, event.id).await.editable);
    core.update_event(edit(&event)).await.unwrap();
}

#[tokio::test]
async fn detached_occurrence_is_not_rewritten_as_a_new_master() {
    let raw = EVENT.replace("DTSTART:", "RECURRENCE-ID:20261210T090000Z\r\nDTSTART:");
    let (_temp, core, id) = core(&raw).await;
    let event = listed(&core, id).await;
    assert!(core.update_event(edit(&event)).await.is_err());
    core.calendar_db
        .read(|conn| {
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
}

/// The mails sent so far, oldest first: whom each is to, its subject and
/// the calendar it carries.
async fn mailed(core: &Core) -> Vec<(String, String, String)> {
    let drafts: Vec<i64> = core
        .db
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT id FROM messages WHERE is_draft = 1 ORDER BY id")?;
            Ok(statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?)
        })
        .await
        .unwrap();
    let mut mailed = Vec::new();
    for draft in drafts {
        let raw = core.draft_message(draft).await.unwrap();
        // Headers unfolded, however their lines end.
        let text = String::from_utf8_lossy(&raw)
            .replace("\r\n", "\n")
            .replace("\n ", " ")
            .replace("\n\t", " ");
        let header = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name))
                .unwrap_or_default()
                .to_owned()
        };
        let calendar = crate::mime::parse_message(&raw)
            .unwrap()
            .calendar_parts
            .concat()
            .replace("\r\n ", "");
        mailed.push((header("To: "), header("Subject: "), calendar));
    }
    mailed
}

/// The meeting in [`EVENT`] with more guests: one the organizer's app
/// tells, one no one tells, and the organizer, who is no guest to tell.
fn meeting() -> String {
    EVENT.replace(
        "CATEGORIES:Private",
        "ATTENDEE;CN=Client;SCHEDULE-AGENT=CLIENT:mailto:client@elsewhere.example\r\n\
         ATTENDEE;SCHEDULE-AGENT=NONE:mailto:nobody@elsewhere.example\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:owner@calendar.example\r\n\
         CATEGORIES:Private",
    )
}

#[tokio::test]
async fn guests_hear_of_an_edit_from_the_server_or_from_here() {
    for (sql, told) in [
        // A server that schedules for the organizer tells all but those
        // marked for the organizer's app.
        ("", &["client@elsewhere.example"][..]),
        // One that doesn't, or not for this organizer, tells no one.
        (
            "UPDATE calendar_connections SET auto_schedule = 0",
            &["guest@calendar.example", "client@elsewhere.example"],
        ),
        (
            "UPDATE calendar_connections SET schedule_addresses = '[\"other@calendar.example\"]'",
            &["guest@calendar.example", "client@elsewhere.example"],
        ),
    ] {
        let (_temp, core, id) = core(&meeting()).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
        let event = listed(&core, id).await;
        assert!(event.editable, "{sql}");
        core.update_event(UpdateEventArgs {
            notify: true,
            ..edit(&event)
        })
        .await
        .unwrap();
        let mailed = mailed(&core).await;
        // Everyone invited to the same events shares one mail.
        assert_eq!(mailed.len(), 1, "{sql}");
        let (to, subject, invitation) = &mailed[0];
        for guest in told {
            assert!(to.contains(guest), "{sql}: {to}");
        }
        for not_told in ["nobody@elsewhere.example", "owner@calendar.example"]
            .iter()
            .chain(
                ["guest@calendar.example"]
                    .iter()
                    .filter(|guest| !told.contains(guest)),
            )
        {
            assert!(!to.contains(not_told), "{sql}: {to}");
        }
        assert_eq!(subject, "Updated invitation: Moved appointment");
        assert!(invitation.contains("METHOD:REQUEST"), "{invitation}");
        assert!(
            invitation.contains("SUMMARY:Moved appointment"),
            "{invitation}"
        );
        assert!(
            invitation.contains("DTSTART:20261210T100000Z"),
            "{invitation}"
        );
        // The server's own parameters and the user's reminders stay home.
        assert!(!invitation.contains("SCHEDULE-AGENT"), "{invitation}");
        assert!(
            invitation.contains("ORGANIZER;CN=Owner:mailto:owner@calendar.example"),
            "{invitation}"
        );
    }
}

#[tokio::test]
async fn edits_tell_no_one_unasked_or_when_the_server_does() {
    let (_temp, core, id) = core(EVENT).await;
    let event = listed(&core, id).await;
    core.update_event(edit(&event)).await.unwrap();
    let event = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&event)
    })
    .await
    .unwrap();
    assert!(mailed(&core).await.is_empty());
}

#[tokio::test]
async fn an_account_that_only_receives_changes_no_meeting_it_would_have_to_tell() {
    let (_temp, core, id) = core(EVENT).await;
    core.db
        .write(|conn| {
            conn.execute("UPDATE accounts SET smtp_host = '' WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = listed(&core, id).await;
    // Its server tells the guest.
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&event)
    })
    .await
    .unwrap();
    // This app would have to.
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET auto_schedule = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = listed(&core, id).await;
    let error = core
        .update_event(UpdateEventArgs {
            notify: true,
            summary: "Moved again".into(),
            ..edit(&event)
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("only receives mail"), "{error}");
    let unchanged = listed(&core, id).await;
    assert_eq!(unchanged.summary.as_deref(), Some("Moved appointment"));
    assert_eq!(unchanged.starts_at, event.starts_at);
    // Nor one where the edit invites someone this app would tell.
    let (_temp, core, id) = core_without_guests().await;
    core.db
        .write(|conn| {
            conn.execute("UPDATE accounts SET smtp_host = '' WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = listed(&core, id).await;
    let error = core
        .update_event(UpdateEventArgs {
            notify: true,
            attendees: vec![Address {
                name: None,
                email: "new@elsewhere.example".into(),
            }],
            ..edit(&event)
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("only receives mail"), "{error}");
    let event = listed(&core, id).await;
    assert_eq!(event.summary.as_deref(), Some("Appointment"));
    assert!(event.attendees.is_empty());
    core.calendar_db
        .read(|conn| {
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
}

/// [`core`] with an appointment no one else is invited to, on a server
/// that doesn't schedule.
async fn core_without_guests() -> (tempfile::TempDir, Core, i64) {
    let raw = EVENT
        .lines()
        .filter(|line| !line.starts_with("ATTENDEE"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let (temp, core, id) = core(&raw).await;
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET auto_schedule = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core, id)
}

#[tokio::test]
async fn guests_of_a_meeting_made_here_hear_of_its_edits() {
    let (_temp, core, _) = core_without_guests().await;
    let event = core
        .create_event(CreateEventArgs {
            account_id: 1,
            calendar_id: None,
            summary: "Planning".into(),
            description: None,
            location: None,
            join_url: None,
            starts_at: 1_796_893_200_000,
            ends_at: 1_796_896_800_000,
            all_day: false,
            attendees: vec![Address {
                name: Some("Guest".into()),
                email: "guest@elsewhere.example".into(),
            }],
        })
        .await
        .unwrap();
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&event)
    })
    .await
    .unwrap();
    let mailed = mailed(&core).await;
    assert_eq!(mailed.len(), 2, "{mailed:?}");
    assert_eq!(mailed[0].1, "Invitation: Planning");
    let (to, subject, invitation) = &mailed[1];
    assert!(to.contains("guest@elsewhere.example"), "{to}");
    assert_eq!(subject, "Updated invitation: Moved appointment");
    assert!(invitation.contains("METHOD:REQUEST"), "{invitation}");
    assert!(
        invitation.contains("DTSTART:20261210T100000Z"),
        "{invitation}"
    );
}

/// A meeting made here with a guest and the organizer, who is no guest to
/// invite, in the calendar `calendar_id` or else the account's default.
fn planning(calendar_id: Option<i64>) -> CreateEventArgs {
    CreateEventArgs {
        account_id: 1,
        calendar_id,
        summary: "Planning".into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: 1_796_893_200_000,
        ends_at: 1_796_896_800_000,
        all_day: false,
        attendees: vec![
            Address {
                name: Some("Guest".into()),
                email: "guest@elsewhere.example".into(),
            },
            Address {
                name: None,
                email: "owner@calendar.example".into(),
            },
        ],
    }
}

#[tokio::test]
async fn a_new_meetings_guests_are_invited_by_its_server_or_from_here() {
    // A server that schedules for the organizer invites the guests, in the
    // calendar chosen and in the default one, which a meeting made without
    // one goes to.
    let (_temp, core, _) = core(EVENT).await;
    for calendar_id in [Some(1), None] {
        let event = core.create_event(planning(calendar_id)).await.unwrap();
        assert_eq!(event.calendar_id, Some(1));
    }
    assert!(mailed(&core).await.is_empty());
    // So does Exchange in a Microsoft 365 calendar, and it tells them of
    // every change too.
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET kind = 'microsoft'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = core.create_event(planning(Some(1))).await.unwrap();
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&event)
    })
    .await
    .unwrap();
    assert!(mailed(&core).await.is_empty());
    // A server that doesn't schedule leaves the invitation to this app.
    core.calendar_db
        .write(|conn| {
            conn.execute(
                "UPDATE calendar_connections SET kind = 'generic', auto_schedule = 0",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut args = planning(None);
    args.description = Some("Agenda".into());
    core.create_event_with_details(
        args,
        calendar::editor::EventEditorPatch {
            categories: Some(vec!["Planning".into()]),
            html: Some("<p><b>Agenda</b></p>".into()),
            rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
            reminders: Some(vec![15]),
        },
    )
    .await
    .unwrap();
    let mailed = mailed(&core).await;
    assert_eq!(mailed.len(), 1, "{mailed:?}");
    let (to, subject, invitation) = &mailed[0];
    assert!(to.contains("guest@elsewhere.example"), "{to}");
    assert!(!to.contains("owner@calendar.example"), "{to}");
    assert_eq!(subject, "Invitation: Planning");
    assert!(invitation.contains("METHOD:REQUEST"), "{invitation}");
    assert!(invitation.contains("SUMMARY:Planning"), "{invitation}");
    assert!(invitation.contains("CATEGORIES:Planning"), "{invitation}");
    assert!(
        invitation.contains("X-ALT-DESC;FMTTYPE=text/html:"),
        "{invitation}"
    );
    assert!(
        invitation.contains("RRULE:FREQ=WEEKLY;COUNT=3"),
        "{invitation}"
    );
    assert!(
        !invitation.contains("BEGIN:VALARM"),
        "invitations do not send the organizer's private alarms"
    );
}

#[derive(Default)]
struct ChosenCalendarPut(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl Transport for ChosenCalendarPut {
    async fn request(
        &self,
        method: &str,
        url: &str,
        _depth: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse> {
        assert_eq!(method, "PUT");
        assert!(
            url.starts_with("https://second.calendar.example/team/"),
            "{url}"
        );
        let body = body.unwrap();
        let event = calendar::parse_ics(&body).remove(0);
        assert_eq!(event.location.as_deref(), Some("Room 2"));
        let mut writes = self.0.lock().unwrap();
        let shift = if writes.is_empty() { 0 } else { 3_600_000 };
        assert_eq!(event.starts_at_ms, 1_796_893_200_000 + shift);
        assert_eq!(event.ends_at_ms, Some(1_796_896_800_000 + shift));
        assert!(!event.all_day);
        if writes.is_empty() {
            assert_eq!(headers, &[("If-None-Match", "*")]);
            assert_eq!(event.summary.as_deref(), Some("Planning"));
        } else {
            assert_eq!(headers, &[("If-Match", "\"saved\"")]);
            assert_eq!(url, writes[0]);
            assert_eq!(event.summary.as_deref(), Some("Moved appointment"));
        }
        writes.push(url.to_owned());
        Ok(DavResponse {
            status: 201,
            etag: Some("\"saved\"".into()),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn chosen_calendar_on_another_account_receives_creation_and_edits_but_not_local_events() {
    let (_temp, core, _) = core(EVENT).await;
    core.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO accounts
                     (id, email, provider, auth_kind, username, incoming_host,
                      incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                 SELECT 2, 'owner@second.example', provider, auth_kind, username, incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
                 FROM accounts WHERE id = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                 VALUES (2, 2, 'generic', 'https://second.calendar.example/');
                 INSERT INTO calendars (id, account_id, connection_id, url, is_default)
                 VALUES (2, 2, 2, 'https://second.calendar.example/default/', 1),
                        (8, 2, 2, 'https://second.calendar.example/team/', 0);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let event = core
        .create_event(CreateEventArgs {
            account_id: 2,
            calendar_id: Some(8),
            attendees: Vec::new(),
            location: Some("Room 2".into()),
            ..planning(None)
        })
        .await
        .unwrap();
    assert_eq!(event.account_id, 2);
    assert_eq!(event.calendar_id, Some(8));
    let server = ChosenCalendarPut::default();
    for edited in [false, true] {
        if edited {
            core.update_event(edit(&event)).await.unwrap();
        }
        let routes = core
            .calendar_db
            .read(|conn| {
                assert!(
                    crate::caldav::route::pending(conn, 1, &[], &OwnAddresses::default())?
                        .pushes
                        .is_empty()
                );
                crate::caldav::route::pending(conn, 2, &[], &OwnAddresses::default())
            })
            .await
            .unwrap();
        assert_eq!(routes.pushes[&2].len(), 1);
        assert_eq!(routes.pushes[&2][0].calendar.id, 8);
        assert!(
            crate::caldav::push::push_routed(
                &core.calendar_db,
                &core.bus,
                &server,
                2,
                "owner@second.example",
                &routes.pushes[&2],
            )
            .await
            .unwrap()
        );
    }
    assert_eq!(server.0.lock().unwrap().len(), 2);
    let local = core
        .create_event(CreateEventArgs {
            account_id: 0,
            calendar_id: None,
            attendees: Vec::new(),
            ..planning(None)
        })
        .await
        .unwrap();
    core.update_event(edit(&local)).await.unwrap();
    assert_eq!(local.account_id, 0);
    assert_eq!(local.calendar_id, None);
    core.calendar_db
        .read(move |conn| {
            for account in [0, 1, 2] {
                assert!(
                    crate::caldav::route::pending(conn, account, &[], &OwnAddresses::default())?
                        .pushes
                        .is_empty()
                );
            }
            assert!(repo::calendar::dirty_rows(conn, 2)?.is_empty());
            let row = repo::calendar::sync_row_for(conn, local.id)?.unwrap();
            assert_eq!(row.event.account_id, 0);
            assert_eq!(row.event.calendar_id, None);
            assert_eq!(row.caldav_href, None);
            // Local rows may be marked dirty for persistence. They have no
            // provider write queued and cannot route to another account.
            let queued: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pending_actions
                 WHERE account_id = 0 AND kind = 'cal_put'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(queued, 0);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_chosen_calendar_that_became_unwritable_is_not_silently_replaced_by_a_default() {
    let (_temp, core, _) = core(EVENT).await;
    for (field, value) in [("read_only", 1), ("enabled", 0)] {
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    &format!("UPDATE calendars SET {field} = ?1 WHERE id = 1"),
                    [value],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let before = core.list_events(0, 2_000_000_000_000).await.unwrap().len();
        let error = core
            .create_event(CreateEventArgs {
                attendees: Vec::new(),
                ..planning(Some(1))
            })
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("read-only") || error.to_string().contains("disabled"),
            "{error}"
        );
        assert_eq!(
            core.list_events(0, 2_000_000_000_000).await.unwrap().len(),
            before
        );
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "UPDATE calendars SET read_only = 0, enabled = 1 WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_account_that_only_receives_makes_only_meetings_its_server_invites_to() {
    let (_temp, core, _) = core(EVENT).await;
    core.db
        .write(|conn| {
            conn.execute("UPDATE accounts SET smtp_host = '' WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    // Its server invites the guests.
    core.create_event(planning(Some(1))).await.unwrap();
    assert!(mailed(&core).await.is_empty());
    // This app would have to, so nothing is saved.
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET auto_schedule = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let before = core.list_events(0, 2_000_000_000_000).await.unwrap().len();
    let error = core.create_event(planning(None)).await.unwrap_err();
    assert!(error.to_string().contains("only receives mail"), "{error}");
    assert_eq!(
        core.list_events(0, 2_000_000_000_000).await.unwrap().len(),
        before
    );
    assert!(mailed(&core).await.is_empty());
}

#[tokio::test]
async fn untitled_events_may_stay_untitled_and_titled_ones_keep_a_title() {
    let raw = EVENT.replace("SUMMARY:Appointment\r\n", "");
    let (_temp, untitled, id) = core(&raw).await;
    let event = listed(&untitled, id).await;
    assert_eq!(event.summary, None);
    untitled
        .update_event(UpdateEventArgs {
            summary: " ".into(),
            ..edit(&event)
        })
        .await
        .unwrap();
    let (_temp, titled, id) = core(EVENT).await;
    let event = listed(&titled, id).await;
    let error = titled
        .update_event(UpdateEventArgs {
            summary: String::new(),
            ..edit(&event)
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("needs a title"), "{error}");
}

#[tokio::test]
async fn an_event_without_an_end_keeps_none() {
    let raw = EVENT.replace("DTEND:20261210T100000Z\r\n", "");
    let (_temp, core, id) = core(&raw).await;
    let event = listed(&core, id).await;
    assert_eq!(event.ends_at, None);
    core.update_event(edit(&event)).await.unwrap();
    let row = core
        .calendar_db
        .read(move |conn| Ok(repo::calendar::sync_row_for(conn, id)?.unwrap()))
        .await
        .unwrap();
    assert_eq!(row.event.ends_at, None);
    let body = crate::caldav::push::build_put_body(&row, Some("owner@calendar.example"));
    assert!(body.contains("DTSTART:20261210T100000Z"), "{body}");
    assert!(
        !body.contains("DTEND") && !body.contains("DURATION"),
        "{body}"
    );
}

#[test]
fn guests_are_told_from_here_only_when_no_server_tells_them() {
    const COPY: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
        UID:meeting@calendar.example\r\nDTSTART:20261210T090000Z\r\n\
        ORGANIZER:mailto:owner@calendar.example\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:Owner@Calendar.example\r\n\
        ATTENDEE:mailto:server@elsewhere.example\r\n\
        ATTENDEE;SCHEDULE-AGENT=CLIENT:mailto:client@elsewhere.example\r\n\
        ATTENDEE;SCHEDULE-AGENT=NONE:mailto:none@elsewhere.example\r\n\
        ATTENDEE:mailto:room@calendar.example\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";
    let mut own = OwnAddresses::default();
    own.insert("owner@calendar.example".into());
    // The server schedules for the owner and an address of theirs that
    // isn't an identity here.
    let scheduling = Scheduling {
        auto_schedule: true,
        addresses: vec![
            "owner@calendar.example".into(),
            "room@calendar.example".into(),
        ],
    };
    let told = |on_server: bool, scheduling: Option<&Scheduling>| {
        guests_to_tell(COPY, "owner@calendar.example", on_server, scheduling, &own)
            .into_iter()
            .map(|guest| guest.email)
            .collect::<Vec<_>>()
    };
    assert_eq!(told(true, Some(&scheduling)), ["client@elsewhere.example"]);
    let everyone = ["server@elsewhere.example", "client@elsewhere.example"];
    assert_eq!(told(false, Some(&scheduling)), everyone);
    let not_scheduling = Scheduling {
        auto_schedule: false,
        ..scheduling.clone()
    };
    assert_eq!(told(true, Some(&not_scheduling)), everyone);
    let for_others = Scheduling {
        auto_schedule: true,
        addresses: vec!["other@calendar.example".into()],
    };
    assert_eq!(
        told(true, Some(&for_others)),
        [
            "server@elsewhere.example",
            "client@elsewhere.example",
            "room@calendar.example"
        ]
    );
    assert_eq!(
        told(false, None),
        [
            "server@elsewhere.example",
            "client@elsewhere.example",
            "room@calendar.example"
        ]
    );
}

#[tokio::test]
async fn answers_heard_here_go_up_for_guests_the_server_leaves_to_the_organizer() {
    let (_temp, core, id) = core(&meeting()).await;
    // Every guest answered by mail, and the organizer's own answer changed.
    core.calendar_db
        .write(move |conn| {
            let mut event = repo::calendar::get(conn, id)?.unwrap();
            for guest in &mut event.attendees {
                guest.partstat = Some("DECLINED".into());
                guest.answered_at = Some(1_793_000_000_000);
            }
            conn.execute(
                "UPDATE calendar_events SET attendees_json = ?2 WHERE id = ?1",
                rusqlite::params![id, serde_json::to_string(&event.attendees)?],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut own = OwnAddresses::default();
    own.insert("owner@calendar.example".into());
    let sent_up = |sql: &'static str, own: OwnAddresses| {
        let core = &core;
        async move {
            core.calendar_db
                .write(move |conn| {
                    conn.execute_batch(sql)?;
                    let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                    let calendar = repo::caldav::get_calendar(conn, 1)?.unwrap();
                    let scheduling =
                        repo::caldav::scheduling(conn, 1)?.map(|(scheduling, _)| scheduling);
                    Ok(
                        answers_to_send_up(&row, &calendar, scheduling.as_ref(), &own)
                            .into_iter()
                            .map(|(guest, answer)| format!("{guest} {answer}"))
                            .collect::<Vec<_>>(),
                    )
                })
                .await
                .unwrap()
        }
    };
    // The server schedules for the organizer and takes in the answers of
    // the guests it tells: those of the others go up.
    assert_eq!(
        sent_up("", own.clone()).await,
        [
            "client@elsewhere.example DECLINED",
            "nobody@elsewhere.example DECLINED"
        ]
    );
    // A server that doesn't schedule takes in none.
    assert_eq!(
        sent_up(
            "UPDATE calendar_connections SET auto_schedule = 0",
            own.clone()
        )
        .await,
        [
            "guest@calendar.example DECLINED",
            "client@elsewhere.example DECLINED",
            "nobody@elsewhere.example DECLINED"
        ]
    );
    // One that hasn't said whether it schedules may take them in itself.
    assert_eq!(
        sent_up(
            "UPDATE calendar_connections SET auto_schedule = 1, schedule_checked_at = NULL",
            own.clone()
        )
        .await,
        [
            "client@elsewhere.example DECLINED",
            "nobody@elsewhere.example DECLINED"
        ]
    );
    // Not for a meeting someone else organizes, through Google, or in a
    // calendar the user may only read.
    assert!(sent_up("", OwnAddresses::default()).await.is_empty());
    assert!(
        sent_up(
            "UPDATE calendar_connections SET kind = 'google'",
            own.clone()
        )
        .await
        .is_empty()
    );
    assert!(
        sent_up(
            "UPDATE calendar_connections SET kind = 'generic';
             UPDATE calendars SET read_only = 1",
            own.clone()
        )
        .await
        .is_empty()
    );
    // Answers the copy has already stay as they are.
    let copy_answered = meeting().replace("PARTSTAT=ACCEPTED", "PARTSTAT=DECLINED");
    let copy_answered = copy_answered.replace(
        "ATTENDEE;CN=Client;SCHEDULE-AGENT=CLIENT:",
        "ATTENDEE;CN=Client;SCHEDULE-AGENT=CLIENT;PARTSTAT=DECLINED:",
    );
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET ical_raw = ?2 WHERE id = ?1",
                rusqlite::params![id, copy_answered],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        sent_up("UPDATE calendars SET read_only = 0", own.clone()).await,
        ["nobody@elsewhere.example DECLINED"]
    );
    // Answers the event here only took from its server stay there.
    core.calendar_db
        .write(move |conn| {
            let mut event = repo::calendar::get(conn, id)?.unwrap();
            for guest in &mut event.attendees {
                guest.answered_at = None;
            }
            conn.execute(
                "UPDATE calendar_events SET attendees_json = ?2 WHERE id = ?1",
                rusqlite::params![id, serde_json::to_string(&event.attendees)?],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(sent_up("", own).await.is_empty());
}
