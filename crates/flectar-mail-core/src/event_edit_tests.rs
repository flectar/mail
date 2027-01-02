use super::{answers_to_send_up, guests_to_tell, server_schedules, server_tells_guests};
use crate::caldav::discovery::Scheduling;
use crate::caldav::{DavResponse, Transport};
use crate::config::Paths;
use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::models::{
    Address, Calendar, CalendarConnectionKind, CalendarEvent, CancellationNotice, CreateEventArgs,
    EventAttendee, UpdateEventArgs,
};
use crate::{Core, caldav, calendar};

const EVENT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
    UID:appointment@calendar.example\r\nSUMMARY:Appointment\r\n\
    DTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\n\
    ORGANIZER;CN=Owner;SCHEDULE-AGENT=SERVER:mailto:owner@calendar.example\r\n\
    ATTENDEE;CN=Guest;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:guest@calendar.example\r\n\
    CATEGORIES:Private\r\nX-OTHER-CLIENT:keep this\r\n\
    BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n\
    END:VEVENT\r\nEND:VCALENDAR\r\n";

#[tokio::test]
async fn metadata_only_saves_keep_sequence_skip_guest_mail_and_survive_reopening() {
    use calendar::editor::EventEditorPatch;
    for scope in ["event", "series", "occurrence"] {
        for field in ["categories", "description", "html"] {
            let mut raw = meeting().replace(
                "SUMMARY:Appointment",
                "SUMMARY:Appointment\r\nDESCRIPTION:Original body\r\n\
                 X-ALT-DESC;FMTTYPE=text/html:<p><b>Original body</b></p>",
            );
            if scope != "event" {
                raw = raw.replace(
                    "SUMMARY:Appointment",
                    "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
                );
            }
            let (temp, core, id) = core(&raw).await;
            core.db
                .write(|conn| {
                    conn.execute("UPDATE accounts SET smtp_host = '' WHERE id = 1", [])?;
                    Ok(())
                })
                .await
                .unwrap();
            let before = listed(&core, id).await;
            let occurrence = (scope == "occurrence").then_some(before.recurrence_id.unwrap_or(0));
            let mut args = unchanged_edit(&before);
            args.occurrence = occurrence;
            args.notify = true;
            let patch = match field {
                "categories" => EventEditorPatch {
                    categories: Some(vec!["Edited category".into()]),
                    html: Some("<p><b>Original body</b></p>".into()),
                    rrule: (scope != "event").then(|| "FREQ=DAILY;COUNT=3".into()),
                    ..Default::default()
                },
                "description" => {
                    args.description = Some("Edited plain body".into());
                    EventEditorPatch::default()
                }
                _ => EventEditorPatch {
                    html: Some(
                        "<h2>Edited rich body</h2><p><b>Bold</b> <i>Italic</i> \
                         <u>Underline</u> <span style=\"color:#b91c1c\">Color</span><br>Next line</p>\
                         <ul><li>Bullet one</li><li>Bullet two</li></ul>\
                         <ol><li>Number one</li><li>Number two</li></ol>\
                         <p><a href=\"https://example.com/agenda\">Agenda link</a></p>\
                         <table><tbody><tr><td>First cell</td><td>Second cell</td></tr></tbody></table>"
                            .into(),
                    ),
                    ..Default::default()
                },
            };
            core.update_event_with_details(args, patch).await.unwrap();
            assert!(mailed(&core).await.is_empty(), "{scope}/{field}");
            let read = move |conn: &mut rusqlite::Connection| -> Result<_> {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(row.sequence, 0, "{scope}/{field}");
                let raw = crate::caldav::push::build_put_body(&row, None);
                let event = calendar::parse_ics(&raw)
                    .into_iter()
                    .find(|event| event.recurrence_id_ms == occurrence)
                    .unwrap();
                assert_eq!(event.sequence, 0, "{scope}/{field}");
                if field == "html" {
                    let plain = event.description.as_deref().unwrap();
                    assert!(plain.contains("• Bullet one\n• Bullet two"), "{plain}");
                    assert!(plain.contains("1. Number one\n2. Number two"), "{plain}");
                    assert!(plain.contains("https://example.com/agenda"), "{plain}");
                    assert!(
                        plain.contains("First cell") && plain.contains("Second cell"),
                        "{plain}"
                    );
                    assert!(plain.contains("Next line\n"), "{plain}");
                }
                Ok((raw, row.edited))
            };
            let (saved_raw, edited) = core.calendar_db.read(read).await.unwrap();
            if occurrence.is_none() {
                assert_eq!(
                    edited,
                    if field == "categories" {
                        repo::calendar::EditedFields::CATEGORIES
                    } else {
                        repo::calendar::EditedFields::DESCRIPTION
                    }
                );
            }
            let details = core.event_editor_details(id, occurrence).await.unwrap();
            if field == "categories" {
                assert_eq!(details.categories, vec!["Edited category"]);
            } else if field == "html" {
                let html = details.html.as_ref().unwrap();
                for retained in [
                    "<h2>",
                    "<b>",
                    "<i>",
                    "<u>",
                    "color:#b91c1c",
                    "<ul>",
                    "<ol>",
                    "<table>",
                    "https://example.com/agenda",
                ] {
                    assert!(html.contains(retained), "lost {retained}: {html}");
                }
            } else {
                assert!(
                    details.html.is_none(),
                    "old HTML cannot hide the edited plain text"
                );
            }
            core.calendar_db
                .read(move |conn| {
                    let kind = if occurrence.is_some() {
                        crate::caldav::task::OCCURRENCE_KIND
                    } else {
                        "cal_put"
                    };
                    assert!(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pending_actions WHERE kind = ?1 AND state = 'pending')",
                        [kind],
                        |row| row.get::<_, bool>(0),
                    )?);
                    Ok(())
                })
                .await
                .unwrap();
            drop(core);
            let reopened = Core::start_mail_ui(Paths::for_tests(temp.path()))
                .await
                .unwrap();
            assert_eq!(
                reopened.event_editor_details(id, occurrence).await.unwrap(),
                details
            );
            reopened
                .calendar_db
                .read(move |conn| {
                    let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                    let raw = crate::caldav::push::build_put_body(&row, None);
                    let text = |raw: &str| {
                        calendar::parse_ics(raw)
                            .into_iter()
                            .find(|event| event.recurrence_id_ms == occurrence)
                            .unwrap()
                            .description
                    };
                    assert_eq!(text(&raw), text(&saved_raw));
                    assert_eq!(row.edited, edited);
                    Ok(())
                })
                .await
                .unwrap();
            assert!(mailed(&reopened).await.is_empty());
        }
    }
}

#[tokio::test]
async fn old_push_ack_keeps_newer_same_sequence_metadata_and_its_queue() {
    for field in ["categories", "html", "description"] {
        let raw = meeting().replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3\r\nDESCRIPTION:Original body\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<p><b>Original body</b></p>",
        );
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        core.update_event(edit(&before)).await.unwrap();
        let pushed = core
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, id))
            .await
            .unwrap()
            .unwrap();
        let pushed_raw = crate::caldav::push::build_put_body(&pushed, None);
        let mut args = unchanged_edit(&pushed.event);
        args.notify = true;
        let mut patch = calendar::editor::EventEditorPatch::default();
        match field {
            "categories" => patch.categories = Some(vec!["Newer category".into()]),
            "html" => patch.html = Some("<p><i>Original body</i></p>".into()),
            _ => args.description = Some("Newer plain body".into()),
        }
        core.update_event_with_details(args, patch).await.unwrap();
        core.calendar_db
            .write(move |conn| {
                let newer = repo::calendar::sync_row_for(conn, id)?.unwrap();
                let newer_raw = newer.ical_raw.clone();
                assert_eq!(newer.sequence, pushed.sequence, "{field}");
                if field == "html" {
                    assert_eq!(newer.event.description, pushed.event.description);
                }
                repo::calendar::clear_dirty_set_etag(
                    conn, id, pushed.sequence, 1, "/cal/existing.ics", Some("\"ack-old\""), &pushed_raw,
                )?;
                let after = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(after.ical_raw, newer_raw, "don't overwrite {field}");
                assert_eq!(after.server_raw.as_deref(), Some(pushed_raw.as_str()));
                assert_eq!(after.etag.as_deref(), Some("\"ack-old\""));
                assert_eq!(after.edited, newer.edited);
                assert_eq!(repo::calendar::dirty_rows(conn, 1)?.len(), 1);
                assert!(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_actions WHERE kind = 'cal_put' AND state = 'pending')",
                    [], |row| row.get::<_, bool>(0),
                )?);
                let body = crate::caldav::push::build_put_body(&after, None);
                repo::calendar::clear_dirty_set_etag(
                    conn, id, after.sequence, 1, "/cal/existing.ics", Some("\"ack-new\""), &body,
                )?;
                let clean = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert!(clean.edited.is_empty());
                assert!(clean.server_raw.is_none());
                assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
                Ok(())
            })
            .await.unwrap();
        assert!(mailed(&core).await.is_empty());
    }
}

#[tokio::test]
async fn occurrence_saves_do_not_reschedule_a_pending_metadata_only_series_edit() {
    for field in ["categories", "description", "summary"] {
        let raw = meeting().replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
        );
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        core.update_event_with_details(
            unchanged_edit(&before),
            calendar::editor::EventEditorPatch {
                categories: Some(vec!["Pending series category".into()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let pushed = core
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pushed.sequence, 0);
        let pushed_raw = crate::caldav::push::build_put_body(&pushed, None);
        let mut args = unchanged_edit(&before);
        args.occurrence = before.recurrence_id;
        let mut patch = calendar::editor::EventEditorPatch::default();
        match field {
            "categories" => patch.categories = Some(vec!["Pending occurrence category".into()]),
            "description" => args.description = Some("Pending occurrence body".into()),
            _ => args.summary = "Pending occurrence title".into(),
        }
        core.update_event_with_details(args, patch).await.unwrap();
        core.calendar_db
            .write(move |conn| {
                let newer = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(
                    newer.sequence, 0,
                    "an occurrence edit doesn't increment the master: {field}"
                );
                repo::calendar::clear_dirty_set_etag(
                    conn,
                    id,
                    pushed.sequence,
                    1,
                    "/cal/existing.ics",
                    Some("\"old-ack\""),
                    &pushed_raw,
                )?;
                let after = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(after.ical_raw, newer.ical_raw);
                assert_eq!(after.edited, newer.edited);
                assert_eq!(repo::calendar::dirty_rows(conn, 1)?.len(), 1);
                assert_eq!(repo::actions::waiting_occurrences(conn, 1)?.len(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn supplied_unchanged_occurrence_metadata_keeps_reminder_saves_private() {
    let (_temp, core, id) = graph_series().await;
    let before = listed(&core, id).await;
    let occurrence = before.recurrence_id;
    let shown = core.event_editor_details(id, occurrence).await.unwrap();
    assert_eq!(shown.categories, vec!["Instance category"]);
    assert_ne!(
        shown.categories,
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories
    );
    let snapshot = core
        .calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            Ok((row.sequence, row.ical_raw, row.edited))
        })
        .await
        .unwrap();
    core.update_event_with_details(
        UpdateEventArgs {
            occurrence,
            notify: true,
            ..unchanged_edit(&before)
        },
        calendar::editor::EventEditorPatch {
            categories: Some(shown.categories),
            html: shown.html,
            rrule: shown.rrule,
            reminders: Some(vec![30]),
            zones: None,
        },
    )
    .await
    .unwrap();
    assert!(mailed(&core).await.is_empty());
    assert_eq!(
        core.event_reminder_choice(id, occurrence)
            .await
            .unwrap()
            .minutes,
        vec![30]
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!((row.sequence, row.ical_raw, row.edited), snapshot);
            assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
            let kinds = conn
                .prepare("SELECT kind FROM pending_actions WHERE state = 'pending'")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(kinds, vec![crate::caldav::task::REMINDERS_KIND]);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn pending_graph_whole_series_edits_and_deletes_override_provider_instances() {
    let (_temp, core, id) = graph_series().await;
    let provider = core.list_events(0, 2_000_000_000_000).await.unwrap();
    assert_eq!(provider.len(), 2);
    assert!(
        provider
            .iter()
            .all(|event| event.id == id && event.editable)
    );
    let master = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, id))
        .await
        .unwrap()
        .unwrap();
    let mut args = unchanged_edit(&master.event);
    args.summary = "Pending whole-series title".into();
    args.starts_at += 7_200_000;
    args.ends_at = args.ends_at.map(|end| end + 7_200_000);
    args.series = true;
    core.update_event(args).await.unwrap();
    let pending = core.list_events(0, 2_000_000_000_000).await.unwrap();
    assert_eq!(
        pending.len(),
        3,
        "use the pending local expansion, not two stale instances"
    );
    for (index, event) in pending.iter().enumerate() {
        assert_eq!(event.id, id);
        assert!(event.editable);
        assert_eq!(event.summary.as_deref(), Some("Pending whole-series title"));
        assert_eq!(
            event.starts_at,
            master.event.starts_at + 7_200_000 + index as i64 * 86_400_000
        );
    }
    core.calendar_db
        .read(move |conn| {
            assert_eq!(repo::calendar::dirty_rows(conn, 1)?.len(), 1);
            assert_eq!(conn.query_row(
            "SELECT COUNT(*) FROM calendar_events WHERE series_master_id = 'created-master'",
            [], |row| row.get::<_, i64>(0),
        )?, 2, "listing does not delete the provider copies");
            Ok(())
        })
        .await
        .unwrap();
    core.delete_event(id, false).await.unwrap();
    assert!(
        core.list_events(0, 2_000_000_000_000)
            .await
            .unwrap()
            .is_empty()
    );
    core.calendar_db.read(move |conn| {
        let rows = repo::calendar::dirty_rows(conn, 1)?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].deleted);
        assert!(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_actions WHERE kind = 'cal_delete' AND state = 'pending')",
            [], |row| row.get::<_, bool>(0),
        )?);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn pending_graph_metadata_and_recurrence_removal_do_not_show_stale_instances() {
    for remove_rule in [false, true] {
        let (_temp, core, id) = graph_series().await;
        let master = core
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, id))
            .await
            .unwrap()
            .unwrap();
        core.update_event_with_details(
            unchanged_edit(&master.event),
            calendar::editor::EventEditorPatch {
                categories: Some(vec!["Pending series category".into()]),
                rrule: remove_rule.then(String::new),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
        assert_eq!(events.len(), if remove_rule { 1 } else { 3 });
        assert!(
            events
                .iter()
                .all(|event| event.id == id && event.summary.as_deref() == Some("Appointment"))
        );
        if !remove_rule {
            let reopened = core
                .event_editor_details(id, events[0].recurrence_id)
                .await
                .unwrap();
            assert_eq!(
                reopened.categories,
                vec!["Pending series category"],
                "the editor must not overlay stale provider metadata"
            );
        }
    }
}

#[tokio::test]
async fn graph_series_precedence_does_not_grant_remote_master_edit_rights() {
    let (_temp, core, id) = graph_series().await;
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET is_local = 0, dirty = 1 WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| event.id != id && !event.editable && !event.is_local)
    );
    assert!(core.update_event(unchanged_edit(&events[0])).await.is_err());
}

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
        let raw = raw.replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nDESCRIPTION:Styled body\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<p><b>Styled body</b></p>",
        );
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        let unchanged = core
            .event_editor_details(id, before.recurrence_id)
            .await
            .unwrap();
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
                categories: Some(unchanged.categories),
                html: unchanged.html,
                rrule: Some(unchanged.rrule.unwrap_or_default()),
                zones: None,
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
                url: None,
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

/// The moment a clock in `zone` reads that time of 2027.
fn at(zone: &str, month: u32, day: u32, hour: u32) -> i64 {
    let wall = chrono::NaiveDate::from_ymd_opt(2027, month, day)
        .and_then(|day| day.and_hms_opt(hour, 0, 0))
        .unwrap();
    calendar::event_zones::instant(zone, wall).unwrap()
}

fn zones(start: &str, end: &str) -> calendar::editor::EventEditorPatch {
    calendar::editor::EventEditorPatch {
        zones: Some(calendar::event_zones::EventZones {
            start: start.into(),
            end: end.into(),
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_flight_keeps_both_its_zones_as_its_times_change() {
    let (madrid, york) = ("Europe/Madrid", "America/New_York");
    let (_temp, core, _) = core(&meeting()).await;
    let made = core
        .create_event_with_details(
            CreateEventArgs {
                account_id: 1,
                calendar_id: Some(1),
                summary: "Flight".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: at(madrid, 3, 1, 11),
                ends_at: at(york, 3, 1, 13),
                all_day: false,
                attendees: vec![],
                url: None,
            },
            zones(madrid, york),
        )
        .await
        .unwrap();
    let mut later = unchanged_edit(&made);
    later.starts_at = at(madrid, 3, 1, 12);
    later.ends_at = Some(at(york, 3, 1, 14));
    core.update_event(later).await.unwrap();
    let id = made.id;
    let row = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, id))
        .await
        .unwrap()
        .unwrap();
    let raw = crate::caldav::push::build_put_body(&row, None);
    for line in [
        "DTSTART;TZID=Europe/Madrid:20270301T120000\r\n",
        "DTEND;TZID=America/New_York:20270301T140000\r\n",
        "TZID:Europe/Madrid\r\n",
        "TZID:America/New_York\r\n",
    ] {
        assert!(raw.contains(line), "{line} in {raw}");
    }
    let details = core.event_editor_details(id, None).await.unwrap();
    assert_eq!(details.zones, zones(madrid, york).zones);
    // Another zone alone is a change of the times too.
    let shown = core
        .calendar_db
        .read(move |conn| repo::calendar::get(conn, id));
    let shown = shown.await.unwrap().unwrap();
    core.update_event_with_details(unchanged_edit(&shown), zones("Asia/Tokyo", york))
        .await
        .unwrap();
    let details = core.event_editor_details(id, None).await.unwrap();
    assert_eq!(details.zones, zones("Asia/Tokyo", york).zones);
    let after = core
        .calendar_db
        .read(move |conn| repo::calendar::get(conn, id));
    let after = after.await.unwrap().unwrap();
    assert_eq!(
        (after.starts_at, after.ends_at),
        (shown.starts_at, shown.ends_at)
    );
}

#[tokio::test]
async fn a_series_moves_to_another_zone_from_one_of_its_dates() {
    let (madrid, york) = ("Europe/Madrid", "America/New_York");
    let (_temp, core, _) = core(&meeting()).await;
    let start = at(madrid, 3, 1, 10);
    let mut details = zones(madrid, madrid);
    details.rrule = Some("FREQ=WEEKLY;COUNT=4".into());
    let made = core
        .create_event_with_details(
            CreateEventArgs {
                account_id: 1,
                calendar_id: Some(1),
                summary: "Weekly".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: start,
                ends_at: start + 3_600_000,
                all_day: false,
                attendees: vec![],
                url: None,
            },
            details,
        )
        .await
        .unwrap();
    // The same time of day, from the second date on.
    let mut edit = unchanged_edit(&made);
    edit.occurrence = Some(at(madrid, 3, 8, 10));
    edit.series = true;
    edit.starts_at = at(york, 3, 8, 10);
    edit.ends_at = Some(at(york, 3, 8, 11));
    core.update_event_with_details(edit, zones(york, york))
        .await
        .unwrap();
    let mut starts: Vec<_> = core
        .list_events(start - 86_400_000, start + 40 * 86_400_000)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.id == made.id)
        .map(|event| event.starts_at)
        .collect();
    starts.sort_unstable();
    // New York's clocks change on 14 March.
    assert_eq!(starts, [1, 8, 15, 22].map(|day| at(york, 3, day, 10)));
    // One date alone has no zone of its own.
    let shown = made.clone();
    let mut alone = unchanged_edit(&shown);
    alone.occurrence = Some(at(york, 3, 15, 10));
    alone.starts_at = at(york, 3, 15, 12);
    alone.ends_at = Some(at(york, 3, 15, 13));
    assert!(
        core.update_event_with_details(alone, zones(madrid, madrid))
            .await
            .is_err()
    );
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
                url: None,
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
async fn recurrence_must_include_dtstart_on_creation_and_edit_without_partial_saves() {
    let raw = meeting()
        .replace("DTSTART:20261210T090000Z", "DTSTART;VALUE=DATE:20261210")
        .replace("DTEND:20261210T100000Z", "DTEND;VALUE=DATE:20261211");
    let (_temp, core, id) = core(&raw).await;
    let before = listed(&core, id).await;
    for rule in [
        "FREQ=WEEKLY;BYDAY=FR;COUNT=3",
        "FREQ=MONTHLY;BYMONTHDAY=11;COUNT=3",
        "FREQ=MONTHLY;BYDAY=1MO;COUNT=3",
    ] {
        let patch = calendar::editor::EventEditorPatch {
            rrule: Some(rule.into()),
            categories: Some(vec!["Must not partly save".into()]),
            reminders: Some(vec![60]),
            ..Default::default()
        };
        let made = core
            .create_event_with_details(
                CreateEventArgs {
                    account_id: 0,
                    calendar_id: None,
                    summary: "Invalid new series".into(),
                    description: None,
                    location: None,
                    join_url: None,
                    starts_at: before.starts_at,
                    ends_at: before.ends_at.unwrap(),
                    all_day: true,
                    attendees: vec![],
                    url: None,
                },
                patch.clone(),
            )
            .await;
        assert!(
            made.unwrap_err()
                .to_string()
                .contains("include the event's start date"),
            "{rule}"
        );
        let changed = core
            .update_event_with_details(
                UpdateEventArgs {
                    notify: true,
                    ..edit(&before)
                },
                patch,
            )
            .await;
        assert!(
            changed
                .unwrap_err()
                .to_string()
                .contains("include the event's start date"),
            "{rule}"
        );
        core.calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(row.sequence, 0);
                assert_eq!(row.event.summary.as_deref(), Some("Appointment"));
                assert!(row.event.rrule.is_none());
                assert!(row.edited.is_empty());
                assert!(repo::calendar::dirty_rows(conn, 1)?.is_empty());
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |row| row
                        .get::<_, i64>(0))?,
                    1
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
        assert!(mailed(&core).await.is_empty());
    }
    core.update_event_with_details(
        UpdateEventArgs {
            notify: true,
            ..unchanged_edit(&before)
        },
        calendar::editor::EventEditorPatch {
            rrule: Some("FREQ=WEEKLY;BYDAY=TH;COUNT=3".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            assert_eq!(
                row.sequence, 1,
                "a recurrence-only edit advances SEQUENCE once"
            );
            assert!(row.edited.any(repo::calendar::EditedFields::RECURRENCE));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        mailed(&core).await.len(),
        1,
        "an actual rescheduling still tells guests"
    );
}

#[tokio::test]
async fn metadata_save_preserves_a_floating_dtstart_and_floating_until() {
    let raw = meeting()
        .replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;UNTIL=20261220T090000",
        )
        .replace("T090000Z", "T090000")
        .replace("T100000Z", "T100000");
    let (_temp, core, id) = core(&raw).await;
    let before = listed(&core, id).await;
    core.update_event_with_details(
        UpdateEventArgs {
            notify: true,
            ..unchanged_edit(&before)
        },
        calendar::editor::EventEditorPatch {
            categories: Some(vec!["Floating event".into()]),
            rrule: Some("FREQ=DAILY;UNTIL=20261220T090000".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let raw = crate::caldav::push::build_put_body(&row, None);
            assert!(raw.contains("DTSTART:20261210T090000\r\n"), "{raw}");
            assert!(
                raw.contains("RRULE:FREQ=DAILY;UNTIL=20261220T090000\r\n"),
                "{raw}"
            );
            assert_eq!(row.sequence, 0);
            assert_eq!(row.edited, repo::calendar::EditedFields::CATEGORIES);
            Ok(())
        })
        .await
        .unwrap();
    assert!(mailed(&core).await.is_empty());
}

#[tokio::test]
async fn new_local_repeat_validates_dtstart_on_its_clock_not_the_utc_date() {
    use chrono::TimeZone;
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let start = chrono::Local
        .with_ymd_and_hms(2026, 12, 11, 0, 30, 0)
        .unwrap()
        .timestamp_millis();
    let made = core
        .create_event_with_details(
            CreateEventArgs {
                account_id: 0,
                calendar_id: None,
                summary: "Friday just after midnight".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: start,
                ends_at: start + 3_600_000,
                all_day: false,
                attendees: vec![],
                url: None,
            },
            calendar::editor::EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;BYDAY=FR;COUNT=3".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(made.starts_at, start);
    assert_eq!(
        core.event_editor_details(made.id, None)
            .await
            .unwrap()
            .rrule
            .as_deref(),
        Some("FREQ=WEEKLY;BYDAY=FR;COUNT=3")
    );
}

#[tokio::test]
async fn unchanged_outlook_month_end_rule_does_not_block_metadata_saves() {
    let (_temp, core, id) = graph_series().await;
    let row = core
        .calendar_db
        .write(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let raw = row
                .ical_raw
                .unwrap()
                .replace("FREQ=DAILY;COUNT=3", "FREQ=MONTHLY;BYMONTHDAY=31;COUNT=3");
            repo::calendar::set_series_copy(
                conn,
                id,
                &raw,
                Some("FREQ=MONTHLY;BYMONTHDAY=31;COUNT=3"),
            )?;
            Ok(repo::calendar::sync_row_for(conn, id)?.unwrap())
        })
        .await
        .unwrap();
    core.update_event_with_details(
        unchanged_edit(&row.event),
        calendar::editor::EventEditorPatch {
            categories: Some(vec!["Metadata only".into()]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let details = core.event_editor_details(id, None).await.unwrap();
    assert_eq!(details.categories, vec!["Metadata only"]);
    assert_eq!(
        details.rrule.as_deref(),
        Some("FREQ=MONTHLY;BYMONTHDAY=31;COUNT=3")
    );
}

#[test]
fn mode_changes_keep_moved_exception_identities_and_exdates_on_both_clocks() {
    const CHILD: &str = "FLECTAR_TEST_EXCEPTION_MODE_CLOCK";
    if std::env::var_os(CHILD).is_none() {
        for zone in ["UTC", "Europe/Copenhagen"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "event_edit::tests::mode_changes_keep_moved_exception_identities_and_exdates_on_both_clocks",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", zone)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{zone}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for (named, duration_property, midnight) in [
                (false, false, false),
                (true, false, false),
                (false, true, false),
                (true, true, false),
                (false, false, true),
                (true, false, true),
            ] {
                let mut raw = mode_exception_fixture(named, "090000", "100000");
                if duration_property {
                    let end = if named {
                        "DTEND;TZID=Europe/Copenhagen:20261212T100000"
                    } else {
                        "DTEND:20261212T100000Z"
                    };
                    raw = raw.replace(end, "DURATION:PT1H");
                }
                if midnight {
                    raw = raw
                        .replace("T090000", "T000000")
                        .replace("T100000", "T010000")
                        .replace("UNTIL=20261214T080000Z", "UNTIL=20261213T230000Z");
                }
                let parsed = calendar::parse_ics(&raw);
                let source = parsed
                    .iter()
                    .find(|event| event.recurrence_id_ms.is_none())
                    .unwrap()
                    .clone();
                let exception = parsed
                    .iter()
                    .find(|event| event.recurrence_id_ms.is_some())
                    .unwrap()
                    .clone();
                for selected_exception in [false, true] {
                let (_temp, core, id) = core(&raw).await;
                let before = core.list_events(0, 2_000_000_000_000).await.unwrap();
                assert_eq!(before.len(), 4);
                let own = before
                    .iter()
                    .find(|event| event.recurrence_id == exception.recurrence_id_ms)
                    .unwrap();
                assert_eq!(own.summary.as_deref(), Some("Own title"));
                assert_eq!(own.starts_at, exception.starts_at_ms);
                assert_eq!(own.description.as_deref(), Some("Own body"));
                let mut pending = unchanged_edit(own);
                pending.summary = "Pending own title".into();
                pending.starts_at += 86_400_000;
                pending.ends_at = pending.ends_at.map(|end| end + 86_400_000);
                pending.occurrence = own.recurrence_id;
                core.update_event(pending).await.unwrap();
                core.calendar_db.write(move |conn| {
                    // A queued duration can already equal the master's after
                    // an earlier edit. It must still acquire the new units.
                    conn.execute(
                        "UPDATE pending_actions SET payload = json_set(payload, '$.change.length', 3600000)
                         WHERE kind = 'cal_occurrence' AND state = 'pending'
                           AND json_extract(payload, '$.eventId') = ?1",
                        [id],
                    )?;
                    Ok(())
                }).await.unwrap();
                for all_day in [true, false] {
                    let master = core
                        .calendar_db
                        .read(move |conn| repo::calendar::get(conn, id))
                        .await
                        .unwrap()
                        .unwrap();
                    let start = if all_day {
                        calendar::parse_dt("20261210").unwrap().0
                    } else {
                        source.starts_at_ms
                    };
                    let duration = if all_day { 86_400_000 } else { 3_600_000 };
                    let shown = core.list_events(0, 2_000_000_000_000).await.unwrap();
                    let selected = shown.iter().find(|event| event.recurrence_id
                        == Some(master.starts_at + if selected_exception { 86_400_000 } else { 0 })).unwrap();
                    let selected_start = start + if selected_exception { 3 * 86_400_000 } else { 0 };
                    let mut args = unchanged_edit(selected);
                    args.starts_at = selected_start;
                    args.ends_at = Some(selected_start + duration);
                    args.all_day = all_day;
                    args.occurrence = selected.recurrence_id;
                    args.series = true;
                    core.update_event_with_details(args, Default::default())
                        .await
                        .unwrap();
                    let original = start + 86_400_000;
                    let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
                    assert_eq!(
                        events.len(),
                        4,
                        "mode {all_day}: EXDATE still excludes the same date"
                    );
                    assert!(
                        !events
                            .iter()
                            .any(|event| event.recurrence_id == Some(start + 3 * 86_400_000))
                    );
                    let own = events
                        .iter()
                        .find(|event| event.recurrence_id == Some(original))
                        .unwrap();
                    assert_eq!(
                        own.starts_at,
                        start + 3 * 86_400_000,
                        "keep the independently moved day"
                    );
                    assert_eq!(own.ends_at, Some(own.starts_at + duration));
                    assert_eq!(own.all_day, all_day);
                    assert_eq!(own.summary.as_deref(), Some("Pending own title"));
                    assert_eq!(own.description.as_deref(), Some("Own body"));
                    assert!(
                        core.event_editor_details(id, Some(original))
                            .await
                            .unwrap()
                            .html
                            .unwrap()
                            .contains("<b>Own body</b>")
                    );
                    core.calendar_db
                        .read(move |conn| {
                            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                            let raw = row.ical_raw.unwrap();
                            let own = calendar::parse_ics(&raw)
                                .into_iter()
                                .find(|event| event.recurrence_id_ms == Some(original))
                                .unwrap();
                            assert_eq!(own.all_day, all_day);
                            assert_eq!(own.starts_at_ms, start + 3 * 86_400_000);
                            assert_eq!(own.ends_at_ms, Some(own.starts_at_ms + duration));
                            if duration_property {
                                assert!(
                                    raw.contains(if all_day {
                                        "DURATION:P1D\r\n"
                                    } else {
                                        "DURATION:PT1H\r\n"
                                    }),
                                    "{raw}"
                                );
                            }
                            if all_day {
                                assert!(
                                    raw.contains("RECURRENCE-ID;VALUE=DATE:20261211\r\n"),
                                    "{raw}"
                                );
                                assert!(raw.contains("EXDATE;VALUE=DATE:20261213\r\n"), "{raw}");
                                assert!(raw.contains("DTSTART;VALUE=DATE:20261213\r\n"), "{raw}");
                            } else {
                                // On this device's time zone, which a series
                                // given a time of day goes on.
                                let zone = std::env::var("TZ").unwrap();
                                // chrono::Local on Windows ignores the child process's TZ.
                                let local = jiff::tz::TimeZone::get(&zone)
                                    .unwrap()
                                    .to_datetime(jiff::Timestamp::from_millisecond(original).unwrap());
                                let wall = local.strftime("%Y%m%dT%H%M%S");
                                assert!(
                                    raw.contains(&format!("RECURRENCE-ID;TZID={zone}:{wall}\r\n")),
                                    "{raw}"
                                );
                                assert!(!raw.contains("RECURRENCE-ID;VALUE=DATE:"), "{raw}");
                            }
                            let pending = repo::actions::waiting_occurrences(conn, 1)?;
                            assert_eq!(pending.len(), 1);
                            let pending: crate::caldav::task::QueuedOccurrence = serde_json::from_value(pending[0].clone())?;
                            assert_eq!(pending.occurrence, original);
                            let change = pending.change.unwrap();
                            assert_eq!(change.starts_at, Some(start + 3 * 86_400_000));
                            assert_eq!(change.length, Some(duration));
                            assert_eq!(change.summary.as_deref(), Some("Pending own title"));
                            Ok(())
                        })
                        .await
                        .unwrap();
                }
                }
            }
        });
}

#[tokio::test]
async fn mode_changes_reject_unrepresentable_exception_timing_without_partial_saves() {
    for (start, end) in [("090000", "110000"), ("130000", "140000")] {
        let raw = mode_exception_fixture(false, start, end);
        assert!(!calendar::edit::mode_change_preserves_exceptions(
            &raw,
            "appointment@calendar.example",
            true
        ));
        let (_temp, core, id) = core(&raw).await;
        let before = core
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, id))
            .await
            .unwrap()
            .unwrap();
        let shown = core.list_events(0, 2_000_000_000_000).await.unwrap();
        let selected = shown
            .iter()
            .find(|event| event.summary.as_deref() == Some("Own title"))
            .unwrap();
        let mut args = unchanged_edit(selected);
        args.all_day = true;
        args.starts_at = calendar::parse_dt("20261212").unwrap().0;
        args.ends_at = Some(args.starts_at + 86_400_000);
        args.occurrence = selected.recurrence_id;
        args.series = true;
        let error = core
            .update_event_with_details(args, Default::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exceptions"), "{error}");
        core.calendar_db
            .read(move |conn| {
                let after = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(after.event.all_day, before.event.all_day);
                assert_eq!(after.event.starts_at, before.event.starts_at);
                assert_eq!(after.sequence, before.sequence);
                assert_eq!(after.ical_raw, before.ical_raw);
                assert_eq!(after.edited, before.edited);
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
        let after = core.list_events(0, 2_000_000_000_000).await.unwrap();
        assert_eq!(
            after
                .iter()
                .map(|event| (
                    event.recurrence_id,
                    event.starts_at,
                    event.ends_at,
                    &event.summary
                ))
                .collect::<Vec<_>>(),
            shown
                .iter()
                .map(|event| (
                    event.recurrence_id,
                    event.starts_at,
                    event.ends_at,
                    &event.summary
                ))
                .collect::<Vec<_>>(),
        );
    }
}

fn mode_exception_fixture(named: bool, own_start: &str, own_end: &str) -> String {
    let time = |name: &str, date: &str, time: &str| {
        if named {
            format!("{name};TZID=Europe/Copenhagen:{date}T{time}")
        } else {
            format!("{name}:{date}T{time}Z")
        }
    };
    let raw = meeting()
        .replace("DTSTART:20261210T090000Z", &time("DTSTART", "20261210", "090000"))
        .replace("DTEND:20261210T100000Z", &time("DTEND", "20261210", "100000"))
        .replace("SUMMARY:Appointment", &format!(
            "SUMMARY:Appointment\r\nDESCRIPTION:Series body\r\nRRULE:FREQ=DAILY;UNTIL=20261214T{}Z\r\n{}",
            if named { "080000" } else { "090000" },
            time("EXDATE", "20261213", "090000"),
        ));
    raw.replace("END:VCALENDAR\r\n", &format!(
        "BEGIN:VEVENT\r\nUID:appointment@calendar.example\r\n{}\r\n{}\r\n{}\r\n\
         SUMMARY:Own title\r\nDESCRIPTION:Own body\r\nX-ALT-DESC;FMTTYPE=text/html:<p><b>Own body</b></p>\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n",
        time("RECURRENCE-ID", "20261211", "090000"),
        time("DTSTART", "20261212", own_start),
        time("DTEND", "20261212", own_end),
    ))
}

#[tokio::test]
async fn save_all_moves_the_series_to_another_day_only_with_an_explicit_rule_change() {
    for changed_rule in [false, true] {
        let raw = EVENT.replace(
            "SUMMARY:Appointment",
            "SUMMARY:Appointment\r\nRRULE:FREQ=WEEKLY;BYDAY=TH;COUNT=3",
        );
        let (_temp, core, id) = core(&raw).await;
        let before = core.list_events(0, 2_000_000_000_000).await.unwrap();
        assert_eq!(before.len(), 3);
        let selected = &before[1];
        let mut args = unchanged_edit(selected);
        args.starts_at += 86_400_000;
        args.ends_at = args.ends_at.map(|end| end + 86_400_000);
        args.occurrence = selected.recurrence_id;
        args.series = true;
        core.update_event_with_details(
            args,
            calendar::editor::EventEditorPatch {
                rrule: changed_rule.then(|| "FREQ=WEEKLY;BYDAY=FR;COUNT=3".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let after = core.list_events(0, 2_000_000_000_000).await.unwrap();
        assert_eq!(after.len(), 3);
        for (index, event) in after.iter().enumerate() {
            let moved = changed_rule || index == 1;
            assert_eq!(
                event.starts_at,
                before[index].starts_at + if moved { 86_400_000 } else { 0 }
            );
        }
        core.calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                assert_eq!(
                    row.event.rrule.as_deref(),
                    Some(if changed_rule {
                        "FREQ=WEEKLY;BYDAY=FR;COUNT=3"
                    } else {
                        "FREQ=WEEKLY;BYDAY=TH;COUNT=3"
                    })
                );
                assert_eq!(
                    repo::actions::waiting_occurrences(conn, 1)?.len(),
                    if changed_rule { 0 } else { 1 }
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn switching_event_mode_converts_unchanged_until_and_rejects_invalid_explicit_ends_atomically()
 {
    use chrono::{Local, TimeZone};
    let timed = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;UNTIL=20261220T090000Z",
    );
    let all_day = timed
        .replace("DTSTART:20261210T090000Z", "DTSTART;VALUE=DATE:20261210")
        .replace("DTEND:20261210T100000Z", "DTEND;VALUE=DATE:20261211")
        .replace("UNTIL=20261220T090000Z", "UNTIL=20261220");
    let floating = timed
        .replace("T090000Z", "T090000")
        .replace("T100000Z", "T100000");
    for raw in [timed, floating, all_day] {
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
            core.update_event_with_details(
                saved.clone(),
                calendar::editor::EventEditorPatch {
                    rrule: Some(
                        if saved.all_day {
                            "FREQ=DAILY;UNTIL=20261221T090000Z"
                        } else {
                            "FREQ=DAILY;UNTIL=20261221"
                        }
                        .into()
                    ),
                    ..patch.clone()
                }
            )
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
        // A series given a time of day goes on this device's time zone,
        // where its last day ends.
        let rule = if saved.all_day {
            "FREQ=DAILY;UNTIL=20261220".to_owned()
        } else {
            let end = Local
                .with_ymd_and_hms(2026, 12, 20, 23, 59, 59)
                .earliest()
                .unwrap();
            format!(
                "FREQ=DAILY;UNTIL={}",
                calendar::fmt_utc(end.timestamp_millis())
            )
        };
        let changed = core.update_event_with_details(saved, patch).await.unwrap();
        assert_ne!(changed.all_day, before.all_day);
        assert_eq!(
            core.event_editor_details(id, None)
                .await
                .unwrap()
                .rrule
                .as_deref(),
            Some(rule.as_str())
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
        zones: None,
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
            zones: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        core.event_editor_details(id, None).await.unwrap(),
        calendar::editor::EventEditorDetails {
            // The zone it repeated in stays.
            zones: details.zones,
            ..Default::default()
        }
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
                url: None,
            },
            EventEditorPatch {
                categories: Some(vec!["Work".into()]),
                html: Some("<p><b>Agenda</b></p>".into()),
                rrule: Some("FREQ=DAILY;COUNT=3".into()),
                reminders: Some(vec![5, 15]),
                zones: None,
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
        url: None,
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

async fn graph_series() -> (tempfile::TempDir, Core, i64) {
    let raw = meeting().replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nDESCRIPTION:Master body\r\n\
         X-ALT-DESC;FMTTYPE=text/html:<p><b>Master body</b></p>\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (temp, core, id) = core(&raw).await;
    core.calendar_db.write(move |conn| {
        conn.execute("UPDATE calendar_connections SET kind = 'microsoft'", [])?;
        conn.execute(
            "UPDATE calendar_events SET is_local = 1, caldav_href = 'created-master' WHERE id = ?1",
            [id],
        )?;
        for date in ["20261211", "20261212"] {
            let raw = meeting()
                .replace("appointment@calendar.example", &format!("{date}@graph"))
                .replace("20261210", date)
                .replace("CATEGORIES:Private", "CATEGORIES:Instance category")
                .replace("SUMMARY:Appointment", &format!(
                    "SUMMARY:Provider instance\r\nRECURRENCE-ID:{date}T090000Z\r\n\
                     DESCRIPTION:Instance body\r\nX-ALT-DESC;FMTTYPE=text/html:<p><i>Instance body</i></p>",
                ));
            let event = calendar::parse_ics(&raw).remove(0);
            repo::calendar::upsert_remote(conn, 1, 1, date, "etag", &raw, &event)?;
            repo::calendar::set_series_master(conn, 1, date, "created-master", "appointment@calendar.example")?;
        }
        Ok(())
    }).await.unwrap();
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

fn unchanged_edit(event: &CalendarEvent) -> UpdateEventArgs {
    UpdateEventArgs {
        summary: event.summary.clone().unwrap_or_default(),
        starts_at: event.starts_at,
        ends_at: event.ends_at,
        ..edit(event)
    }
}

#[tokio::test]
async fn pending_graph_move_appears_once_in_its_new_window() {
    let (_temp, core, id) = graph_series().await;
    let before = listed(&core, id).await;
    let mut args = unchanged_edit(&before);
    args.occurrence = before.recurrence_id;
    args.starts_at -= 86_400_000;
    args.ends_at = args.ends_at.map(|e| e - 86_400_000);
    let new = args.starts_at;
    core.update_event(args).await.unwrap();
    let old_range = core
        .list_events(before.starts_at - 1, before.starts_at + 1)
        .await
        .unwrap();
    let new_range = core.list_events(new - 1, new + 1).await.unwrap();
    let wide = core
        .list_events(new - 1, before.starts_at + 1)
        .await
        .unwrap();
    assert_eq!((old_range.len(), new_range.len(), wide.len()), (0, 1, 1));
    assert_eq!(new_range[0].starts_at, new);
    assert_eq!(new_range[0].recurrence_id, before.recurrence_id);
}

#[tokio::test]
async fn save_all_updates_the_selected_exception_and_its_pending_metadata() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, id) = core(&raw).await;
    let before = listed(&core, id).await;
    let mut args = unchanged_edit(&before);
    args.occurrence = before.recurrence_id;
    for (name, series) in [("First", false), ("Final", true)] {
        args.series = series;
        core.update_event_with_details(
            args.clone(),
            calendar::editor::EventEditorPatch {
                categories: Some(vec![name.into()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let opened = core
            .event_editor_details(id, args.occurrence)
            .await
            .unwrap();
        assert_eq!(opened.categories, vec![name]);
    }
    assert_eq!(
        core.event_editor_details(id, None)
            .await
            .unwrap()
            .categories,
        ["Final"]
    );
    let pending = core
        .calendar_db
        .read(|conn| repo::actions::waiting_occurrences(conn, 1))
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0]["change"]["editor"]["categories"],
        serde_json::json!(["Final"])
    );
}

/// A date is changed, and then all dates from that one while its first change
/// is on its way. What was saved last goes up after it, where the series has
/// that date then, and so isn't lost when the server refuses the first one
/// (#2187).
#[tokio::test]
async fn save_all_queues_the_date_again_while_its_first_change_goes_up() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    for moves in [0, 3_600_000] {
        let (_temp, core, id) = core(&raw).await;
        let before = listed(&core, id).await;
        let mut args = unchanged_edit(&before);
        args.occurrence = before.recurrence_id;
        args.summary = "First".into();
        args.location = Some("Room 1".into());
        core.update_event(args.clone()).await.unwrap();
        let claimed = core.calendar_db.write(|conn| {
            let id: i64 = conn.query_row(
                "SELECT id FROM pending_actions WHERE kind = 'cal_occurrence'",
                [],
                |row| row.get(0),
            )?;
            repo::actions::try_claim(conn, id)
        });
        assert!(claimed.await.unwrap());
        args.series = true;
        args.summary = "Final".into();
        args.starts_at += moves;
        args.ends_at = args.ends_at.map(|end| end + moves);
        core.update_event(args).await.unwrap();

        let changes = core
            .calendar_db
            .read(|conn| {
                Ok(conn
                    .prepare(
                        "SELECT state, payload FROM pending_actions
                         WHERE kind = 'cal_occurrence' ORDER BY id",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<(String, String)>>>()?)
            })
            .await
            .unwrap();
        let states: Vec<_> = changes.iter().map(|(state, _)| state.as_str()).collect();
        assert_eq!(states, ["inflight", "pending"], "moved by {moves}");
        let [first, last] = [0, 1]
            .map(|change| serde_json::from_str::<serde_json::Value>(&changes[change].1).unwrap());
        assert_eq!(last["change"]["summary"], "Final", "{last}");
        assert_eq!(last["occurrence"], first["occurrence"], "moved by {moves}");
    }
}

/// As the last, up to the server. Whether it takes the first change, refuses
/// it or its answer is lost, it has in the end what was saved last.
#[tokio::test]
async fn save_all_leaves_the_server_with_what_was_saved_last() {
    use crate::caldav::listing::tests::{Server, connected, serve};
    use std::sync::Arc;
    for first in ["taken", "refused", "lost"] {
        let temp = tempfile::tempdir().unwrap();
        let secrets = temp.path().join("credentials.json");
        let secrets = crate::credentials::DevelopmentFileCredentialStore::new(secrets);
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), Arc::new(secrets))
                .await
                .unwrap();
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let server = Arc::new(Server::with(&["work"]));
        connected(&core.calendar_db, &serve(server.clone()).await).await;
        let ctx = core.sync_ctx();
        let slot = crate::accounts::credentials::Slot::CaldavPassword(1);
        ctx.credentials.store(1, slot, "secret").unwrap();
        caldav::task::run_cycle(&ctx).await;

        let before = core.list_events(0, 2_000_000_000_000).await.unwrap()[1].clone();
        let mut args = unchanged_edit(&before);
        args.occurrence = before.recurrence_id;
        args.summary = "First".into();
        args.location = Some("Room 1".into());
        core.update_event(args.clone()).await.unwrap();
        *server.holds.lock().unwrap() = Some("PUT");
        *server.refuses.lock().unwrap() = (first == "refused").then_some((500, ""));
        *server.loses.lock().unwrap() = (first == "lost").then_some("PUT");
        server.seen();
        let again = async {
            while !server.seen().iter().any(|seen| seen.starts_with("PUT")) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            args.series = true;
            args.summary = "Final".into();
            core.update_event(args).await.unwrap();
            *server.refuses.lock().unwrap() = None;
            *server.holds.lock().unwrap() = None;
        };
        tokio::join!(caldav::task::run_cycle(&ctx), again);
        for _ in 0..3 {
            let due = |conn: &mut rusqlite::Connection| {
                conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
                Ok(())
            };
            core.calendar_db.write(due).await.unwrap();
            caldav::task::run_cycle(&ctx).await;
        }

        let puts = server.puts.lock().unwrap().clone();
        let last = puts.last().unwrap();
        assert!(!last.contains("SUMMARY:First"), "{first} {last}");
        assert_eq!(last.matches("SUMMARY:Final").count(), 2, "{first} {last}");
        assert!(last.contains("LOCATION:Room 1"), "{first} {last}");
        let waiting = core
            .calendar_db
            .read(|conn| repo::actions::waiting_occurrences(conn, 1))
            .await
            .unwrap();
        assert!(waiting.is_empty(), "{first} {waiting:?}");
    }
}

#[tokio::test]
async fn series_move_retargets_other_pending_edits_and_deletions() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, id) = core(&raw).await;
    let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
    let mut args = unchanged_edit(&events[1]);
    args.occurrence = events[1].recurrence_id;
    args.summary = "Only this one".into();
    args.starts_at += 7_200_000;
    args.ends_at = args.ends_at.map(|end| end + 7_200_000);
    let independent_start = args.starts_at;
    core.update_event(args).await.unwrap();
    core.delete_occurrence(id, events[2].recurrence_id.unwrap())
        .await
        .unwrap();
    let mut args = unchanged_edit(&events[0]);
    args.occurrence = events[0].recurrence_id;
    args.series = true;
    args.starts_at += 3_600_000;
    args.ends_at = args.ends_at.map(|end| end + 3_600_000);
    core.update_event(args).await.unwrap();
    let now = core.list_events(0, 2_000_000_000_000).await.unwrap();
    let payload = core
        .calendar_db
        .read(|conn| repo::actions::waiting_occurrences(conn, 1))
        .await
        .unwrap();
    assert_eq!(now.len(), 2);
    assert_eq!(now[1].starts_at, independent_start);
    assert_eq!(payload.len(), 2);
    assert_eq!(payload[0]["occurrence"].as_i64(), now[1].recurrence_id);
    assert_eq!(payload[0]["change"]["startsAt"], independent_start);
    assert_eq!(payload[1]["occurrence"], events[2].starts_at + 3_600_000);
    assert!(payload[1].get("change").is_none());
}

#[tokio::test]
async fn failed_save_all_rolls_back_the_series_and_pending_occurrence() {
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, id) = core(&raw).await;
    let before = listed(&core, id).await;
    let mut args = unchanged_edit(&before);
    args.occurrence = before.recurrence_id;
    args.summary = "Only this one".into();
    core.update_event(args.clone()).await.unwrap();
    let snapshot = move |conn: &mut rusqlite::Connection| {
        let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
        Ok((
            row.event.summary,
            row.ical_raw,
            row.sequence,
            row.edited,
            repo::actions::waiting_occurrences(conn, 1)?,
        ))
    };
    let original = core.calendar_db.read(snapshot).await.unwrap();
    assert_eq!(original.4.len(), 1);
    args.series = true;
    args.summary = "Must roll back".into();
    for kind in ["cal_occurrence", "cal_put"] {
        core.calendar_db
            .write(move |conn| {
                conn.execute_batch(&format!(
                    "DROP TRIGGER IF EXISTS reject_queue;
                 CREATE TRIGGER reject_queue BEFORE INSERT ON pending_actions
                 WHEN NEW.kind = '{kind}' BEGIN SELECT RAISE(FAIL, 'queue unavailable'); END;"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        let error = core.update_event(args.clone()).await.unwrap_err();
        assert!(error.to_string().contains("queue unavailable"), "{error}");
        assert_eq!(core.calendar_db.read(snapshot).await.unwrap(), original);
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
        .changed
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
async fn deleting_a_synced_appointment_only_deletes_its_caldav_resource() {
    let raw = plain_event();
    let (_temp, core, id) = core(&raw).await;
    // Same calendar, title and start time, but a different UID and resource.
    core.calendar_db
        .write(move |conn| {
            let other = raw.replace("UID:appointment@", "UID:other@");
            let event = calendar::parse_ics(&other).remove(0);
            repo::calendar::upsert_remote(
                conn,
                1,
                1,
                "/cal/other.ics",
                "\"other\"",
                &other,
                &event,
            )?;
            conn.execute(
                "UPDATE calendar_events SET is_local = 1 WHERE caldav_href = '/cal/other.ics'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let events = core.list_events(0, i64::MAX).await.unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.deletable));
    assert!(events.iter().any(|event| event.id == id && !event.is_local));
    core.delete_event(id, false).await.unwrap();
    let remaining = core.list_events(0, i64::MAX).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].is_local);

    let routes = core
        .calendar_db
        .read(|conn| caldav::route::pending(conn, 1, &[], &OwnAddresses::default()))
        .await
        .unwrap();
    let server = caldav::http::MockTransport::new(vec![DavResponse {
        status: 204,
        ..Default::default()
    }]);
    let synced = caldav::push::push_routed(
        &core.calendar_db,
        &core.bus,
        &server,
        1,
        "owner@calendar.example",
        &routes.pushes[&1],
    )
    .await
    .unwrap();
    assert!(synced.changed && synced.calendar_error.is_none());
    assert_eq!(
        *server.seen.lock().unwrap(),
        [(
            "DELETE".into(),
            "https://dav.calendar.example/cal/existing.ics".into(),
            None
        )]
    );
    assert_eq!(
        server.headers_seen.lock().unwrap()[0]["If-Match"],
        "\"before\""
    );
    assert_eq!(unsent_changes(&core).await, 0);
    assert_eq!(
        listed(&core, remaining[0].id).await.summary,
        remaining[0].summary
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
                .all(|event| event.id != id || (!event.editable && !event.deletable)),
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
            url: None,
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
        // A JMAP server that hasn't said whom it schedules for is asked to
        // send nothing of this app's changes.
        (
            "UPDATE calendar_connections \
             SET kind = 'jmap', remote_account_id = 'a1', schedule_checked_at = NULL",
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

/// As of an edit: from the server or from here, never from both.
#[tokio::test]
async fn guests_hear_of_a_cancellation_from_the_server_or_from_here() {
    let everyone = &["guest@calendar.example", "client@elsewhere.example"][..];
    for (sql, told) in [
        ("", &["client@elsewhere.example"][..]),
        (
            "UPDATE calendar_connections SET auto_schedule = 0",
            everyone,
        ),
        (
            "UPDATE calendar_connections SET schedule_addresses = '[\"other@calendar.example\"]'",
            everyone,
        ),
        (
            "UPDATE calendar_connections SET kind = 'jmap', remote_account_id = 'a1'",
            &["client@elsewhere.example"],
        ),
        // Exchange tells them itself.
        ("UPDATE calendar_connections SET kind = 'microsoft'", &[]),
        // On this device alone no server does.
        ("UPDATE calendar_events SET calendar_id = NULL", everyone),
    ] {
        let (_temp, core, id) = core(&meeting()).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute_batch("UPDATE calendar_events SET is_local = 1")?;
                conn.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
        core.delete_event(id, true).await.unwrap();
        let mailed = mailed(&core).await;
        assert_eq!(mailed.len(), usize::from(!told.is_empty()), "{sql}");
        for (to, _, cancellation) in &mailed {
            assert!(cancellation.contains("METHOD:CANCEL"), "{cancellation}");
            for address in [
                "guest@calendar.example",
                "client@elsewhere.example",
                "nobody@elsewhere.example",
                "owner@calendar.example",
            ] {
                assert_eq!(to.contains(address), told.contains(&address), "{sql}: {to}");
            }
        }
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
            url: None,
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

/// A change that outlived its calendar is a copy beside the meeting the
/// guests know, so an edit of it invites nobody to another one.
#[tokio::test]
async fn no_one_hears_of_an_edit_to_a_conflict_copy() {
    let (_temp, core, _) = core_without_guests().await;
    let event = core.create_event(planning(Some(1))).await.unwrap();
    let copy = core
        .calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (2, 1, 1, 'https://dav.calendar.example/moved/');
                 INSERT INTO calendar_events
                     (account_id, ical_uid, summary, starts_at, calendar_id, caldav_href)
                 SELECT 1, ical_uid, summary, starts_at, 2, '/moved/a.ics'
                 FROM calendar_events WHERE summary = 'Planning';",
            )?;
            repo::caldav::forget_calendar(conn, 1)?;
            let id = conn.query_row(
                "SELECT id FROM calendar_events WHERE account_id = 0",
                [],
                |row| row.get(0),
            )?;
            repo::calendar::get(conn, id)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copy.summary.as_deref(), Some("Planning (conflict copy)"));
    assert_eq!(copy.attendees.len(), event.attendees.len());
    let before = mailed(&core).await.len();
    core.update_event(UpdateEventArgs {
        notify: true,
        ..edit(&copy)
    })
    .await
    .unwrap();
    assert_eq!(mailed(&core).await.len(), before);
    let waiting = core
        .calendar_db
        .read(|conn| repo::calendar::dirty_rows(conn, 1))
        .await
        .unwrap();
    assert!(waiting.is_empty());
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
        url: None,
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
            zones: None,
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
            .changed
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
    let dav = calendar_of(CalendarConnectionKind::Generic);
    let told = |on_server: bool, scheduling: Option<&Scheduling>| {
        let server_tells = server_tells_guests(
            on_server.then_some(&dav),
            "owner@calendar.example",
            scheduling,
            false,
        );
        guests_to_tell(COPY, server_tells, scheduling, &own)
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

fn calendar_of(kind: CalendarConnectionKind) -> Calendar {
    Calendar {
        id: 10,
        account_id: 1,
        connection_id: 1,
        kind,
        url: "https://calendar.example/cal/owner/work/".into(),
        display_name: None,
        color: None,
        color_here: false,
        read_only: false,
        shared_in: false,
        owner: None,
        plain_events_only: false,
        keeps_events: false,
        enabled: true,
        is_default: true,
        last_synced_at: None,
    }
}

#[test]
fn a_jmap_server_tells_the_guests_as_decided_when_the_change_was_made() {
    let guest = |email: &str| EventAttendee {
        email: email.into(),
        name: None,
        partstat: Some("NEEDS-ACTION".into()),
        answered_at: None,
        role: None,
        cutype: None,
    };
    let meeting = CalendarEvent {
        id: 1,
        account_id: 1,
        message_id: None,
        summary: Some("Appointment".into()),
        location: None,
        organizer: Some(" Owner@Calendar.example ".into()),
        description: None,
        attendees: vec![
            guest("owner@calendar.example"),
            guest("guest@elsewhere.example"),
        ],
        join_url: None,
        url: None,
        rsvp_status: None,
        is_local: false,
        editable: false,
        deletable: false,
        calendar_id: Some(10),
        rrule: None,
        starts_at: 1_796_893_200_000,
        ends_at: None,
        all_day: false,
        status: None,
        method: None,
        invited: false,
        answerable: false,
        removable: false,
        private: false,
        owner: None,
        recurrence_id: None,
    };
    let jmap = calendar_of(CalendarConnectionKind::Jmap);
    let scheduling = |addresses: &[&str]| Scheduling {
        auto_schedule: !addresses.is_empty(),
        addresses: addresses
            .iter()
            .map(|address| address.to_string())
            .collect(),
    };
    let owner = scheduling(&["owner@calendar.example"]);
    let decide =
        |event: &CalendarEvent, calendar: &Calendar, scheduling: Option<&Scheduling>, deleting| {
            server_schedules(event, Some(calendar), scheduling, deleting)
        };
    // The organizer's server tells the guests of every change to the
    // meeting; any other server, or one that doesn't say, leaves it here.
    assert!(decide(&meeting, &jmap, Some(&owner), false));
    assert!(decide(&meeting, &jmap, Some(&owner), true));
    assert!(!decide(&meeting, &jmap, None, false));
    assert!(!decide(&meeting, &jmap, Some(&scheduling(&[])), false));
    for kind in [
        CalendarConnectionKind::Generic,
        CalendarConnectionKind::Google,
        CalendarConnectionKind::Microsoft,
    ] {
        assert!(!decide(&meeting, &calendar_of(kind), Some(&owner), true));
    }
    assert!(!server_schedules(&meeting, None, Some(&owner), false));
    // A guest's server declines for them when they delete the meeting, and
    // tells no one of a change they make only to their own copy.
    let invited = scheduling(&["guest@elsewhere.example"]);
    assert!(!decide(&meeting, &jmap, Some(&invited), false));
    assert!(decide(&meeting, &jmap, Some(&invited), true));
    let no_meeting = CalendarEvent {
        organizer: None,
        ..meeting.clone()
    };
    assert!(!decide(&no_meeting, &jmap, Some(&invited), true));
    assert!(!decide(&no_meeting, &jmap, Some(&owner), false));

    // Who mails the guests follows: the JMAP server as decided, and a CalDAV
    // server as it says it schedules.
    let organizer = "owner@calendar.example";
    assert!(server_tells_guests(Some(&jmap), organizer, None, true));
    assert!(!server_tells_guests(
        Some(&jmap),
        organizer,
        Some(&owner),
        false
    ));
    let dav = calendar_of(CalendarConnectionKind::Generic);
    assert!(server_tells_guests(
        Some(&dav),
        organizer,
        Some(&owner),
        false
    ));
    assert!(!server_tells_guests(
        Some(&dav),
        organizer,
        Some(&invited),
        true
    ));
    assert!(!server_tells_guests(None, organizer, Some(&owner), true));
}

/// [`core`] with its calendars on a JMAP server, which schedules for the
/// organizer, the account's address.
async fn core_on_jmap() -> (tempfile::TempDir, Core, i64) {
    core_on_jmap_with(EVENT).await
}

async fn core_on_jmap_with(raw: &str) -> (tempfile::TempDir, Core, i64) {
    let (temp, core, id) = core(raw).await;
    core.calendar_db
        .write(|conn| {
            conn.execute(
                "UPDATE calendar_connections SET kind = 'jmap', remote_account_id = 'a1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core, id)
}

/// Whether the JMAP server is to tell the people of the meeting `id` of
/// the change waiting to go up (see [`server_schedules`]).
async fn server_schedules_of(core: &Core, id: i64) -> bool {
    core.calendar_db
        .read(move |conn| {
            Ok(repo::calendar::sync_row_for(conn, id)?
                .unwrap()
                .server_schedules)
        })
        .await
        .unwrap()
}

/// How each mail owed by the calendar ended, once none is waiting or under
/// way: the server has a mail a moment before that is noted here.
async fn owed_mail_ended(core: &Core) -> Vec<String> {
    let started = std::time::Instant::now();
    loop {
        let states = core
            .calendar_db
            .read(|conn| {
                let states = conn
                    .prepare(
                        "SELECT state FROM pending_actions WHERE kind = 'calendar_mail'
                         ORDER BY id",
                    )?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(states)
            })
            .await
            .unwrap();
        if !states
            .iter()
            .any(|state| ["pending", "inflight"].contains(&state.as_str()))
        {
            return states;
        }
        // More than a busy machine takes.
        assert!(started.elapsed().as_secs() < 60, "still open: {states:?}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_meeting_is_over_when_nothing_of_it_is_left() {
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    let (_temp, core, id) = core(EVENT).await;
    let event = listed(&core, id).await;
    let start = event.starts_at;
    let over = |rrule: Option<&str>, raw: &str, now: i64| {
        let event = CalendarEvent {
            rrule: rrule.map(str::to_owned),
            ..event.clone()
        };
        super::is_over(&event, Some(raw), now)
    };
    let thrice = Some("FREQ=DAILY;COUNT=3");
    let twice = Some("FREQ=YEARLY;INTERVAL=2;COUNT=2");
    for (rrule, last) in [
        (None, start),
        (thrice, start + 2 * DAY),
        (twice, start + 731 * DAY),
    ] {
        assert!(!over(rrule, EVENT, last + HOUR / 2), "{rrule:?}");
        assert!(over(rrule, EVENT, last + HOUR), "{rrule:?}");
    }
    assert!(!over(twice, EVENT, start + HOUR));
    // Dates that no rule makes count too.
    let further = EVENT.replace("SUMMARY:", "RDATE:20261220T090000Z\r\nSUMMARY:");
    assert!(!over(None, &further, start + 5 * DAY));
    assert!(over(None, &further, start + 10 * DAY + HOUR));
    // Ones that go on, however rarely, and one whose rule isn't read.
    for rrule in [
        "FREQ=DAILY",
        "FREQ=YEARLY;INTERVAL=2",
        "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=29",
        "FREQ=SOMETIMES",
    ] {
        assert!(!over(Some(rrule), EVENT, start + 900 * DAY), "{rrule}");
    }
    // An all-day one, also without an end, lasts as long as its day does here.
    let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
    let stored = date.and_time(chrono::NaiveTime::MIN).and_utc();
    let next_day = (date + chrono::Days::new(1)).and_time(chrono::NaiveTime::MIN);
    let next_day = next_day.and_local_timezone(chrono::Local).earliest();
    let next_day = next_day.unwrap().timestamp_millis();
    let raw = EVENT
        .replace(":20261210T090000Z", ";VALUE=DATE:20261210")
        .replace("DTEND:20261210T100000Z\r\n", "");
    for ends_at in [None, Some(stored.timestamp_millis() + DAY)] {
        let event = CalendarEvent {
            all_day: true,
            starts_at: stored.timestamp_millis(),
            ends_at,
            ..event.clone()
        };
        assert!(
            !super::is_over(&event, Some(&raw), next_day - 1),
            "{ends_at:?}"
        );
        assert!(super::is_over(&event, Some(&raw), next_day), "{ends_at:?}");
    }
}

#[tokio::test]
async fn only_an_upcoming_synced_meeting_we_organize_needs_a_jmap_cancellation() {
    let start = chrono::Utc::now().timestamp_millis() + 86_400_000;
    let meeting = EVENT
        .replace("20261210T090000Z", &calendar::fmt_utc(start))
        .replace("20261210T100000Z", &calendar::fmt_utc(start + 3_600_000));
    let invitation = meeting
        .replace("owner@calendar.example", "other@calendar.example")
        .replace("guest@calendar.example", "owner@calendar.example");
    let cancelled = meeting.replace("SUMMARY:", "STATUS:CANCELLED\r\nSUMMARY:");
    let past = EVENT.replace("20261210", "20200101");
    for (raw, deletable, schedules) in [
        (&meeting, true, true),
        (&past, true, false),
        (&invitation, false, false),
        (&cancelled, false, false),
    ] {
        let (_temp, core, id) = core_on_jmap_with(raw).await;
        let event = listed(&core, id).await;
        assert!(!event.is_local);
        assert_eq!(event.deletable, deletable, "{raw}");
        // The question before it says what the deletion then does.
        let notice = core.cancellation_notice(id, None).await.unwrap();
        let told = notice == CancellationNotice::Told;
        core.delete_event(id, false).await.unwrap();
        assert_eq!(server_schedules_of(&core, id).await, schedules, "{raw}");
        assert_eq!(told, schedules, "{raw}");
        assert!(mailed(&core).await.is_empty());
    }
}

/// A CalDAV server refuses a deletion there, so none is offered or queued.
#[tokio::test]
async fn a_calendar_that_keeps_its_events_lets_them_be_edited_and_not_deleted() {
    let cancelled = meeting_in(1, "STATUS:CANCELLED\r\n")
        .replace("owner@calendar.example", "other@calendar.example");
    let series = plain_event().replace("SUMMARY:", "RRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:");
    for made_here in [false, true] {
        for (raw, editable) in [(&plain_event(), true), (&series, true), (&cancelled, false)] {
            let (_temp, core, id) = core(raw).await;
            core.calendar_db
                .write(move |conn| {
                    conn.execute("UPDATE calendar_events SET is_local = ?1", [made_here])?;
                    Ok(())
                })
                .await
                .unwrap();
            let editable = editable || made_here;
            let event = listed(&core, id).await;
            assert_eq!(event.editable, editable, "{raw}");
            assert!(event.deletable || event.removable, "{raw}");
            core.calendar_db
                .write(|conn| {
                    conn.execute("UPDATE calendars SET keeps_events = 1", [])?;
                    Ok(())
                })
                .await
                .unwrap();
            let event = listed(&core, id).await;
            assert_eq!(event.editable, editable, "{raw}");
            assert!(!event.deletable && !event.removable, "{raw}");
            assert!(core.delete_event(id, false).await.is_err(), "{raw}");
            if let Some(date) = event.recurrence_id {
                assert!(core.delete_occurrence(id, date).await.is_err(), "{raw}");
            }
            assert_eq!(unsent_changes(&core).await, 0, "{raw}");
        }
    }
}

/// [`EVENT`] with its start `days` from now, and `line` before its title.
fn meeting_in(days: i64, line: &str) -> String {
    let start = chrono::Utc::now().timestamp_millis() + days * 86_400_000;
    EVENT
        .replace("20261210T090000Z", &calendar::fmt_utc(start))
        .replace("20261210T100000Z", &calendar::fmt_utc(start + 3_600_000))
        .replace("SUMMARY:", &format!("{line}SUMMARY:"))
}

#[tokio::test]
async fn the_question_before_a_deletion_says_if_the_guests_hear_of_it() {
    use CancellationNotice::{MayBeTold, NoGuests, NotTold, Told};
    let guest = "PARTSTAT=ACCEPTED:mailto:guest@";
    let marked =
        |agent: &str| meeting_in(1, "").replace(guest, &format!("SCHEDULE-AGENT={agent};{guest}"));
    let alone = meeting_in(1, "").replace("mailto:guest@", "mailto:owner@");
    let half = marked("CLIENT").replace(
        "CATEGORIES:",
        "ATTENDEE:mailto:other@calendar.example\r\nCATEGORIES:",
    );
    let anothers = || meeting_in(1, "").replace("mailto:owner@", "mailto:other@");
    let connection = |set: &str| format!("UPDATE calendar_connections SET {set}");
    for (raw, sql, expected) in [
        (meeting_in(1, ""), String::new(), Told),
        // Servers leave out what is over as they like.
        (meeting_in(-1, ""), String::new(), MayBeTold),
        (alone, String::new(), NoGuests),
        (marked("CLIENT"), String::new(), NotTold),
        (marked("NONE"), String::new(), NotTold),
        (half, String::new(), MayBeTold),
        (meeting_in(1, ""), connection("auto_schedule = 0"), NotTold),
        (
            meeting_in(1, ""),
            connection("schedule_addresses = '[\"other@calendar.example\"]'"),
            NotTold,
        ),
        // Not known: a server that hasn't said, or not for whom it schedules.
        (
            meeting_in(1, ""),
            connection("schedule_checked_at = NULL"),
            MayBeTold,
        ),
        (
            meeting_in(1, ""),
            connection("schedule_addresses = '[]'"),
            MayBeTold,
        ),
        (
            meeting_in(1, ""),
            "UPDATE calendars SET shared_in = 1".into(),
            MayBeTold,
        ),
        // One the server never had, and one on this device alone.
        (
            meeting_in(1, ""),
            "UPDATE calendar_events SET caldav_href = NULL".into(),
            NotTold,
        ),
        (
            meeting_in(1, ""),
            "UPDATE calendar_events SET calendar_id = NULL".into(),
            NotTold,
        ),
        (meeting_in(1, ""), connection("kind = 'microsoft'"), Told),
        (
            meeting_in(-1, ""),
            connection("kind = 'microsoft'"),
            MayBeTold,
        ),
        // One that someone else organizes isn't cancelled by it.
        (anothers(), String::new(), NoGuests),
        (
            anothers(),
            "UPDATE calendar_events SET calendar_id = NULL".into(),
            NoGuests,
        ),
        // The server knows the organizer as the user, or might.
        (
            anothers(),
            connection("schedule_addresses = '[\"Other@calendar.example\"]'"),
            Told,
        ),
        (
            anothers(),
            "UPDATE calendars SET shared_in = 1".into(),
            MayBeTold,
        ),
        // Outlook and Google are never asked for the user's addresses.
        (
            anothers(),
            connection("kind = 'microsoft', schedule_checked_at = NULL"),
            MayBeTold,
        ),
        (
            anothers(),
            connection("kind = 'google', schedule_checked_at = NULL"),
            MayBeTold,
        ),
        (
            anothers(),
            connection("schedule_checked_at = NULL"),
            MayBeTold,
        ),
    ] {
        let (_temp, core, id) = core(&raw).await;
        let case = format!("{sql}: {raw}");
        core.calendar_db
            .write(move |conn| Ok(conn.execute_batch(&sql)?))
            .await
            .unwrap();
        let notice = core.cancellation_notice(id, None).await.unwrap();
        assert_eq!(notice, expected, "{case}");
    }
}

async fn change_events(core: &Core, set: &'static str) {
    core.calendar_db
        .write(move |conn| {
            conn.execute(&format!("UPDATE calendar_events SET {set}"), [])?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The deletion goes up without an edit that still waits, so the server
/// tells the guests its copy has.
#[tokio::test]
async fn the_question_counts_a_guest_the_server_still_has() {
    use CancellationNotice::Told;
    let (_temp, core, id) = core(&meeting_in(1, "")).await;
    let event = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        attendees: Vec::new(),
        ..edit(&event)
    })
    .await
    .unwrap();
    assert!(listed(&core, id).await.attendees.is_empty());
    assert_eq!(core.cancellation_notice(id, None).await.unwrap(), Told);
    // Also where the edit is in the copy here, and the server's is beside it.
    change_events(
        &core,
        "server_raw = COALESCE(server_raw, ical_raw),
         ical_raw = replace(ical_raw, 'mailto:guest@', 'mailto:owner@')",
    )
    .await;
    assert_eq!(core.cancellation_notice(id, None).await.unwrap(), Told);
}

/// Nor does it tell one added here whom it hasn't invited yet.
#[tokio::test]
async fn the_question_leaves_out_a_guest_the_server_never_had() {
    use CancellationNotice::{NoGuests, NotTold};
    let alone = meeting_in(1, "").replace("mailto:guest@", "mailto:owner@");
    let (_temp, core, id) = core(&alone).await;
    let event = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        attendees: vec![Address {
            name: None,
            email: "guest@calendar.example".into(),
        }],
        ..edit(&event)
    })
    .await
    .unwrap();
    assert_eq!(listed(&core, id).await.attendees.len(), 1);
    assert_eq!(core.cancellation_notice(id, None).await.unwrap(), NoGuests);
    // One the server never had has the guests it has here.
    change_events(&core, "caldav_href = NULL").await;
    assert_eq!(core.cancellation_notice(id, None).await.unwrap(), NotTold);
}

/// A JMAP server isn't asked to tell the guests of a meeting made here that
/// was cancelled on another device.
#[tokio::test]
async fn a_meeting_cancelled_already_is_deleted_without_a_word() {
    use CancellationNotice::{NotTold, Told};
    for (line, asked) in [("", true), ("STATUS:CANCELLED\r\n", false)] {
        let (_temp, core, id) = core_on_jmap_with(&meeting_in(1, line)).await;
        change_events(&core, "is_local = 1").await;
        assert!(listed(&core, id).await.deletable, "{line}");
        let notice = core.cancellation_notice(id, None).await.unwrap();
        assert_eq!(notice, if asked { Told } else { NotTold }, "{line}");
        core.delete_event(id, false).await.unwrap();
        assert_eq!(server_schedules_of(&core, id).await, asked, "{line}");
    }
}

/// Nor of one that stays in a calendar the app can't take it out of.
#[tokio::test]
async fn a_meeting_that_stays_in_another_calendar_isnt_cancelled() {
    use CancellationNotice::{MayBeTold, NotTold, Told};
    let daily = meeting_in(1, "RRULE:FREQ=DAILY;COUNT=5\r\n");
    let start = calendar::parse_ics(&daily)[0].starts_at_ms;
    for (calendars, whole, one) in [
        ("[\"b\"]", Told, Told),
        // One date goes from every calendar, as a change of the series.
        ("[\"b\", \"hidden\"]", NotTold, MayBeTold),
    ] {
        let (_temp, core, id) = core_on_shared_mailbox(&daily, WRITES_ALL).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO jmap_calendar_events
                         (connection_id, remote_id, uid, calendar_ids, object)
                     VALUES (1, 'e1', 'appointment@calendar.example', ?1, '{}')",
                    [calendars],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let notice = core.cancellation_notice(id, None).await.unwrap();
        assert_eq!(notice, whole, "{calendars}");
        let notice = core.cancellation_notice(id, Some(start)).await.unwrap();
        assert_eq!(notice, one, "{calendars}");
    }
}

#[tokio::test]
async fn the_question_for_a_series_is_right_for_one_date_and_for_all() {
    use CancellationNotice::{MayBeTold, NotTold, Told};
    const DAY: i64 = 86_400_000;
    // Its first date is over and the others aren't.
    let running = meeting_in(-1, "RRULE:FREQ=DAILY;COUNT=5\r\n");
    let over = meeting_in(-9, "RRULE:FREQ=DAILY;COUNT=5\r\n");
    // The app can't read this rule, so the series shows once.
    let unread = meeting_in(1, "RRULE:FREQ=SOMETIMES\r\n");
    for jmap in [false, true] {
        for (raw, day, whole, one) in [
            (&running, 0, Told, MayBeTold),
            (&running, 2, Told, Told),
            (&over, 0, if jmap { NotTold } else { MayBeTold }, MayBeTold),
            (&unread, 0, Told, Told),
        ] {
            let (_temp, core, id) = if jmap {
                core_on_jmap_with(raw).await
            } else {
                core(raw).await
            };
            let start = calendar::parse_ics(raw)[0].starts_at_ms;
            let case = format!("JMAP {jmap}, day {day}: {raw}");
            let notice = core.cancellation_notice(id, None).await.unwrap();
            assert_eq!(notice, whole, "{case}");
            let date = Some(start + day * DAY);
            let notice = core.cancellation_notice(id, date).await.unwrap();
            assert_eq!(notice, one, "{case}");
        }
    }
    // A series the app can't read shows without a date to delete apart.
    let (_temp, core, id) = core(&unread).await;
    let event = listed(&core, id).await;
    assert!(event.deletable && event.rrule.is_some() && event.recurrence_id.is_none());
}

#[tokio::test]
async fn a_jmap_server_tells_a_meetings_guests_of_what_they_are_to_hear_of() {
    let tomorrow = chrono::Utc::now().timestamp_millis() + 24 * 3_600_000;
    let planning = || CreateEventArgs {
        starts_at: tomorrow,
        ends_at: tomorrow + 3_600_000,
        ..planning(Some(1))
    };
    // One that schedules for the organizer is asked to as the changes go
    // up, and this app doesn't mail them.
    let (_temp, core, _) = core_on_jmap().await;
    let event = core.create_event(planning()).await.unwrap();
    assert!(server_schedules_of(&core, event.id).await);
    // As though it went up.
    let id = event.id;
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET dirty = 0, server_schedules = 0 WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // An edit kept from them goes up without, unless one they are to hear
    // of goes with it.
    let event = listed(&core, id).await;
    core.update_event(edit(&event)).await.unwrap();
    assert!(!server_schedules_of(&core, id).await);
    let event = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        notify: true,
        summary: "Planning again".into(),
        ..edit(&event)
    })
    .await
    .unwrap();
    assert!(server_schedules_of(&core, id).await);
    // It cancels one deleted, as a CalDAV server does of itself, also when
    // no mail was to go from here.
    core.delete_event(id, false).await.unwrap();
    assert!(server_schedules_of(&core, id).await);
    let event = core.create_event(planning()).await.unwrap();
    core.delete_event(event.id, true).await.unwrap();
    assert!(server_schedules_of(&core, event.id).await);
    // One that is over is cleared away without a word.
    let over = CreateEventArgs {
        starts_at: tomorrow - 7 * 24 * 3_600_000,
        ends_at: tomorrow - 6 * 24 * 3_600_000,
        ..planning()
    };
    let event = core.create_event(over).await.unwrap();
    core.delete_event(event.id, false).await.unwrap();
    assert!(!server_schedules_of(&core, event.id).await);
    assert!(mailed(&core).await.is_empty());

    // One that doesn't leaves the guests to this app.
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET auto_schedule = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = core.create_event(planning()).await.unwrap();
    assert!(!server_schedules_of(&core, event.id).await);
    core.delete_event(event.id, true).await.unwrap();
    assert!(!server_schedules_of(&core, event.id).await);
    // Deleted without a mail, its cancellation reaches no one.
    let event = core.create_event(planning()).await.unwrap();
    core.delete_event(event.id, false).await.unwrap();
    assert!(!server_schedules_of(&core, event.id).await);
    let mailed = mailed(&core).await;
    let subjects = mailed
        .iter()
        .map(|(_, subject, _)| subject.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        subjects,
        [
            "Invitation: Planning",
            "Cancelled: Planning",
            "Invitation: Planning"
        ]
    );
}

/// The rights a server may give the user in someone else's calendar: to
/// read it, to write their own events there, or all of them.
const READS: &[&str] = &["mayReadItems"];
const WRITES_OWN: &[&str] = &["mayReadItems", "mayWriteOwn"];
const WRITES_ALL: &[&str] = &["mayReadItems", "mayWriteOwn", "mayWriteAll"];

/// [`core`], with the event in a calendar of a shared mailbox on a JMAP
/// server, where the user has these `rights`. The server schedules for the
/// mailbox's owner, `owner@calendar.example`.
async fn core_on_shared_mailbox(raw: &str, rights: &[&str]) -> (tempfile::TempDir, Core, i64) {
    let (temp, core, id) = core(raw).await;
    core.db
        .write(|conn| {
            crate::db::testutil::share_account(conn, 1);
            conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let rights: serde_json::Map<_, _> = rights
        .iter()
        .map(|right| ((*right).to_owned(), true.into()))
        .collect();
    let calendar = serde_json::json!({
        "id": "b", "name": "Planning", "isSubscribed": true, "myRights": rights
    });
    core.calendar_db
        .write(move |conn| {
            conn.execute_batch(
                "UPDATE calendar_connections SET kind = 'jmap', remote_account_id = 'a1';
                 UPDATE calendars SET url = 'b';",
            )?;
            let connection = repo::jmap_calendars::of_account(conn, 1)?.unwrap();
            let removed = repo::jmap_calendars::Removed::Unlisted;
            repo::jmap_calendars::put_calendars(conn, &connection, &[calendar], removed)?;
            repo::jmap_calendars::mark_shared_in(conn, connection.id)
        })
        .await
        .unwrap();
    (temp, core, id)
}

/// [`core_on_shared_mailbox`], with the calendar shared by itself: the
/// mailbox of its owner, Owner, isn't open here, and the account is the
/// user's own, `me@calendar.example`. Their own calendar, 2, is the default
/// one, and has the same id on the server.
async fn core_on_shared_calendar(raw: &str, rights: &[&str]) -> (tempfile::TempDir, Core, i64) {
    let (temp, core, id) = core_on_shared_mailbox(raw, rights).await;
    core.db
        .write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET email = 'me@calendar.example',
                     settings_json = json_remove(settings_json, '$.connection.oauthLoginEmail');
                 DELETE FROM sender_identities;",
            )?;
            let account = repo::accounts::get_config(conn, 1)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &account)
        })
        .await
        .unwrap();
    core.calendar_db
        .write(|conn| {
            Ok(conn.execute_batch(
                "UPDATE calendar_connections
                 SET remote_account_id = 'a2', owner_name = 'Owner',
                     owner_address = 'owner@calendar.example';
                 UPDATE calendars SET is_default = 0;
                 INSERT INTO calendar_connections
                     (id, account_id, kind, base_url, remote_account_id,
                      auto_schedule, schedule_addresses, schedule_checked_at)
                 VALUES (2, 1, 'jmap', 'https://dav.calendar.example/', 'a1',
                         1, '[\"me@calendar.example\"]', 1);
                 INSERT INTO calendars (id, account_id, connection_id, url, is_default)
                 VALUES (2, 1, 2, 'b', 1);",
            )?)
        })
        .await
        .unwrap();
    (temp, core, id)
}

/// How someone shares the calendar that the event is in with the user: with
/// their mailbox, which is an account here, or by itself.
#[derive(Debug, Clone, Copy)]
enum Shared {
    Mailbox,
    Calendar,
}

async fn core_on_shared(
    shared: Shared,
    raw: &str,
    rights: &[&str],
) -> (tempfile::TempDir, Core, i64) {
    match shared {
        Shared::Mailbox => core_on_shared_mailbox(raw, rights).await,
        Shared::Calendar => core_on_shared_calendar(raw, rights).await,
    }
}

/// Has the account go by the name `user1`, as a Cyrus without domains names
/// the mailbox of `owner@calendar.example`.
async fn name_by_login(core: &Core) {
    core.db
        .write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET email = 'user1' WHERE id = 1;
                 DELETE FROM sender_identities;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// [`EVENT`] without its organizer and guests.
fn plain_event() -> String {
    EVENT
        .lines()
        .filter(|line| !line.starts_with("ORGANIZER") && !line.starts_with("ATTENDEE"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

async fn unsent_changes(core: &Core) -> usize {
    core.calendar_db
        .read(|conn| Ok(repo::calendar::dirty_rows(conn, 1)?.len()))
        .await
        .unwrap()
}

/// Its owner lets the user write nothing there, their own events, or all of
/// them. Every meeting there is its owner's, so who writes their own events
/// alone has none.
#[tokio::test]
async fn a_shared_calendar_takes_what_its_owner_lets_the_user_write() {
    let plain = plain_event();
    for (shared, rights, events, meetings) in [
        (Shared::Mailbox, READS, false, false),
        (Shared::Mailbox, WRITES_OWN, true, false),
        (Shared::Mailbox, WRITES_ALL, true, true),
        (Shared::Calendar, READS, false, false),
        (Shared::Calendar, WRITES_OWN, true, false),
        (Shared::Calendar, WRITES_ALL, true, true),
    ] {
        for (raw, allowed) in [(plain.as_str(), events), (EVENT, meetings)] {
            let (_temp, core, id) = core_on_shared(shared, raw, rights).await;
            let event = listed(&core, id).await;
            assert_eq!(event.editable, allowed, "{shared:?} {rights:?}");
            let edited = core.update_event(edit(&event)).await;
            assert_eq!(edited.is_ok(), allowed, "{shared:?} {rights:?} {edited:?}");
            assert_eq!(unsent_changes(&core).await, usize::from(allowed));
        }
        // So are events made here.
        let (_temp, core, _) = core_on_shared(shared, &plain, rights).await;
        let meeting = core.create_event(planning(Some(1))).await;
        assert_eq!(
            meeting.is_ok(),
            meetings,
            "{shared:?} {rights:?} {meeting:?}"
        );
        let mut alone = planning(Some(1));
        alone.attendees.clear();
        let made = core.create_event(alone).await;
        assert_eq!(made.is_ok(), events, "{shared:?} {rights:?} {made:?}");
        if let Ok(made) = made {
            // It names no one: the server would take it for a meeting of the
            // calendar's owner.
            assert_eq!(made.organizer.as_deref().unwrap_or_default(), "");
            let event = listed(&core, made.id).await;
            assert!(event.editable);
            core.update_event(edit(&event)).await.unwrap();
        }
    }
    // Nor does an event there become a meeting.
    let (_temp, core, id) = core_on_shared_mailbox(&plain, WRITES_OWN).await;
    let event = listed(&core, id).await;
    let refused = core
        .update_event(UpdateEventArgs {
            attendees: planning(None).attendees,
            ..edit(&event)
        })
        .await
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "you don't have permission to invite people in this calendar"
    );
    assert_eq!(unsent_changes(&core).await, 0);
}

/// Whoever adds a meeting to a shared mailbox's calendar, its owner
/// organizes it, by the address its server schedules for: a Cyrus without
/// domains names the mailbox by a login.
#[tokio::test]
async fn meetings_in_a_shared_mailboxs_calendar_are_its_owners() {
    let (_temp, core, id) = core_on_shared_mailbox(EVENT, WRITES_ALL).await;
    name_by_login(&core).await;
    // Those already there are the mailbox's to change.
    let event = listed(&core, id).await;
    assert!(event.editable && !event.invited);
    let made = core.create_event(planning(Some(1))).await.unwrap();
    assert_eq!(made.organizer.as_deref(), Some("owner@calendar.example"));
    // Its server invites the guests, in the owner's name.
    assert!(server_schedules_of(&core, made.id).await);
    assert!(mailed(&core).await.is_empty());
    let event = listed(&core, made.id).await;
    assert!(event.editable && !event.invited);
    // In the user's own calendar, they organize it as ever.
    let (_temp, core, _) = core_on_jmap().await;
    name_by_login(&core).await;
    let made = core.create_event(planning(Some(1))).await.unwrap();
    assert_eq!(made.organizer.as_deref(), Some("user1"));
}

/// Accepts the invitation `id`.
fn accepting(id: i64) -> crate::models::RsvpEventArgs {
    crate::models::RsvpEventArgs {
        event_id: id,
        response: "accepted".into(),
        comment: None,
        notify: true,
        occurrence: None,
    }
}

/// The answers waiting to go to a calendar server.
async fn answers_queued(core: &Core) -> Vec<serde_json::Value> {
    core.calendar_db
        .read(|conn| {
            let payloads = conn
                .prepare("SELECT payload FROM pending_actions WHERE kind = 'cal_answer'")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(payloads
                .iter()
                .map(|payload| serde_json::from_str(payload).unwrap())
                .collect())
        })
        .await
        .unwrap()
}

/// Who may write every event in a shared mailbox's calendar answers its
/// invitations, for its owner. Anyone else's answer would reach no one.
#[tokio::test]
async fn invitations_in_a_shared_mailboxs_calendar_are_answered_for_its_owner() {
    let invitation = EVENT
        .replace(
            "ORGANIZER;CN=Owner;SCHEDULE-AGENT=SERVER:mailto:owner@calendar.example",
            "ORGANIZER:mailto:carol@elsewhere.example",
        )
        .replace(
            "ATTENDEE;CN=Guest;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:guest@calendar.example",
            "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:owner@calendar.example",
        );
    for (rights, may_answer) in [(READS, false), (WRITES_OWN, false), (WRITES_ALL, true)] {
        let (_temp, core, id) = core_on_shared_mailbox(&invitation, rights).await;
        name_by_login(&core).await;
        let event = listed(&core, id).await;
        assert!(event.invited && !event.editable, "{rights:?}");
        assert!(!event.deletable, "{rights:?}");
        assert_eq!(event.answerable, may_answer, "{rights:?}");
        let answered = core.rsvp_event(accepting(id)).await;
        assert_eq!(answered.is_ok(), may_answer, "{rights:?} {answered:?}");
        let queued = answers_queued(&core).await;
        assert_eq!(queued.len(), usize::from(may_answer));
        if let Some(answer) = queued.first() {
            assert_eq!(answer["attendee"], "owner@calendar.example");
            assert_eq!(answer["schedule"], true);
        }
        assert!(mailed(&core).await.is_empty());
    }
}

/// A meeting in a calendar shared by itself is its owner's, whoever adds it
/// there, and the user is a guest of it like any other. In their own
/// calendar, the same meeting is an invitation to them.
#[tokio::test]
async fn meetings_in_someone_elses_calendar_are_theirs() {
    let with_me = EVENT.replace("guest@calendar.example", "me@calendar.example");
    let (_temp, core, id) = core_on_shared_calendar(&with_me, WRITES_ALL).await;
    let event = listed(&core, id).await;
    assert_eq!(event.owner.as_deref(), Some("Owner"));
    assert!(event.editable && !event.invited);
    // Its server tells the guests, in the owner's name.
    let change = UpdateEventArgs {
        notify: true,
        ..edit(&event)
    };
    core.update_event(change).await.unwrap();
    assert!(server_schedules_of(&core, id).await);
    let mut meeting = planning(Some(1));
    meeting.attendees.push(Address {
        name: None,
        email: "me@calendar.example".into(),
    });
    let made = core.create_event(meeting).await.unwrap();
    assert_eq!(made.organizer.as_deref(), Some("owner@calendar.example"));
    assert!(server_schedules_of(&core, made.id).await);
    let event = listed(&core, made.id).await;
    assert!(event.editable && !event.invited);
    core.delete_event(made.id, true).await.unwrap();
    assert!(server_schedules_of(&core, made.id).await);
    assert!(mailed(&core).await.is_empty());

    let (_temp, core, id) = core_on_shared_calendar(&with_me, WRITES_ALL).await;
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_events SET calendar_id = 2", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let event = listed(&core, id).await;
    assert_eq!(event.owner, None);
    assert!(event.invited && event.answerable && !event.editable);
    assert_eq!(event.rsvp_status.as_deref(), Some("ACCEPTED"));
}

/// The question before a deletion there goes by the owner too: whose server
/// tells the guests, and that the user is one of them.
#[tokio::test]
async fn the_question_before_a_deletion_in_someone_elses_calendar_goes_by_the_owner() {
    use CancellationNotice::{NoGuests, NotTold, Told};
    for (guest, schedules, expected) in [
        ("guest@", true, Told),
        ("me@", true, Told),
        ("me@", false, NotTold),
        ("owner@", true, NoGuests),
    ] {
        let meeting = meeting_in(1, "").replace("mailto:guest@", &format!("mailto:{guest}"));
        let (_temp, core, id) = core_on_shared_calendar(&meeting, WRITES_ALL).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "UPDATE calendar_connections SET auto_schedule = ?1 WHERE id = 1",
                    [schedules],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let case = format!("{guest}, schedules {schedules}");
        assert!(listed(&core, id).await.deletable, "{case}");
        let notice = core.cancellation_notice(id, None).await.unwrap();
        assert_eq!(notice, expected, "{case}");
        core.delete_event(id, false).await.unwrap();
        assert_eq!(server_schedules_of(&core, id).await, schedules, "{case}");
        assert!(mailed(&core).await.is_empty(), "{case}");
    }
}

/// Where the server tells no one in the owner's name, the guests would hear
/// of the owner's meetings from the user, so what they are to hear of isn't
/// done at all.
#[tokio::test]
async fn no_one_hears_of_someone_elses_meetings_from_the_user() {
    let refusal = "the server doesn't send invitations or answers for Owner, \
                   so no one would hear of this";
    for unscheduled in [
        "auto_schedule = 0",
        "auto_schedule = 0, schedule_addresses = '[]'",
        "schedule_checked_at = NULL",
    ] {
        let (_temp, core, id) = core_on_shared_calendar(EVENT, WRITES_ALL).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    &format!("UPDATE calendar_connections SET {unscheduled} WHERE id = 1"),
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let refused = core.create_event(planning(Some(1))).await.unwrap_err();
        assert_eq!(refused.to_string(), refusal, "{unscheduled}");
        let event = listed(&core, id).await;
        assert!(event.editable, "{unscheduled}");
        let change = UpdateEventArgs {
            notify: true,
            ..edit(&event)
        };
        let refused = core.update_event(change).await.unwrap_err();
        assert_eq!(refused.to_string(), refusal, "{unscheduled}");
        core.calendar_db
            .write(|conn| {
                conn.execute("UPDATE calendar_events SET is_local = 1", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let refused = core.delete_event(id, true).await.unwrap_err();
        assert_eq!(refused.to_string(), refusal, "{unscheduled}");
        assert_eq!(unsent_changes(&core).await, 0, "{unscheduled}");

        // What they aren't to hear of is.
        let mut alone = planning(Some(1));
        alone.attendees.clear();
        core.create_event(alone).await.unwrap();
        core.update_event(edit(&event)).await.unwrap();
        assert!(!server_schedules_of(&core, id).await, "{unscheduled}");
        core.delete_event(id, false).await.unwrap();
        assert!(!server_schedules_of(&core, id).await, "{unscheduled}");
        assert!(mailed(&core).await.is_empty(), "{unscheduled}");
    }
}

/// An invitation in a calendar shared by itself is to its owner, also when
/// the user is invited too, and who may write every event there answers for
/// them. Only its server can tell the organizer, whether it has the event
/// yet or not.
#[tokio::test]
async fn invitations_in_someone_elses_calendar_are_answered_for_them() {
    let invitation = EVENT
        .replace(
            "ORGANIZER;CN=Owner;SCHEDULE-AGENT=SERVER:mailto:owner@calendar.example",
            "ORGANIZER:mailto:carol@elsewhere.example",
        )
        .replace(
            "ATTENDEE;CN=Guest;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:guest@calendar.example",
            "ATTENDEE;PARTSTAT=TENTATIVE:mailto:me@calendar.example\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:owner@calendar.example",
        );
    for (rights, schedules, uploaded, may_answer) in [
        (READS, true, true, false),
        (WRITES_OWN, true, true, false),
        (WRITES_ALL, false, true, false),
        (WRITES_ALL, false, false, false),
        (WRITES_ALL, true, false, true),
        (WRITES_ALL, true, true, true),
    ] {
        let (_temp, core, id) = core_on_shared_calendar(&invitation, rights).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "UPDATE calendar_connections SET auto_schedule = ?1 WHERE id = 1",
                    [schedules],
                )?;
                if !uploaded {
                    conn.execute("UPDATE calendar_events SET caldav_href = NULL", [])?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let case = format!("{rights:?}, schedules {schedules}, uploaded {uploaded}");
        let event = listed(&core, id).await;
        assert!(event.invited && !event.editable, "{case}");
        assert_eq!(event.answerable, may_answer, "{case}");
        assert_eq!(event.rsvp_status, None, "{case}");
        let answered = core.rsvp_event(accepting(id)).await;
        assert_eq!(answered.is_ok(), may_answer, "{case} {answered:?}");
        let queued = answers_queued(&core).await;
        assert_eq!(queued.len(), usize::from(may_answer), "{case}");
        if let Some(answer) = queued.first() {
            assert_eq!(answer["attendee"], "owner@calendar.example");
            assert_eq!(answer["schedule"], true);
            let event = listed(&core, id).await;
            assert_eq!(event.rsvp_status.as_deref(), Some("ACCEPTED"));
            let mine = event
                .attendees
                .iter()
                .find(|guest| guest.email == "me@calendar.example");
            assert_eq!(mine.unwrap().partstat.as_deref(), Some("TENTATIVE"));
        }
        assert!(mailed(&core).await.is_empty(), "{case}");
    }
}

/// What the user changed in someone else's calendar and couldn't go up before
/// its owner stopped sharing it stays on this device alone. It was their
/// meeting, so no one hears of what the user does with it from then on.
#[tokio::test]
async fn an_unsent_change_stays_here_once_someone_stops_sharing() {
    let (_temp, core, id) = core_on_shared_calendar(EVENT, WRITES_ALL).await;
    let telling = |event: &CalendarEvent| UpdateEventArgs {
        notify: true,
        ..edit(event)
    };
    let event = listed(&core, id).await;
    core.update_event(telling(&event)).await.unwrap();
    assert!(server_schedules_of(&core, id).await);
    core.calendar_db
        .write(|conn| repo::jmap_calendars::keep_others(conn, 1, &[]))
        .await
        .unwrap();
    let event = listed(&core, id).await;
    assert_eq!((event.account_id, event.calendar_id), (0, None));
    assert!(event.editable && event.owner.is_none());
    core.update_event(telling(&event)).await.unwrap();
    assert!(!server_schedules_of(&core, id).await);
    core.delete_event(id, false).await.unwrap();
    assert_eq!(unsent_changes(&core).await, 0);
    assert!(mailed(&core).await.is_empty());
}

/// New events go to someone else's calendar only when the user picks it.
#[tokio::test]
async fn someone_elses_calendar_is_never_the_default() {
    let (_temp, core, _) = core_on_shared_calendar(EVENT, WRITES_ALL).await;
    let refusal = "new events can't go to someone else's calendar by default";
    let refused = core.set_default_calendar(1).await.unwrap_err();
    assert_eq!(refused.to_string(), refusal);
    // Nor on the server.
    let default = crate::models::CalendarChange::MakeDefault { id: "b".into() };
    let refused = core.change_jmap_calendars(1, Some("a2"), default).await;
    assert_eq!(refused.unwrap_err().to_string(), refusal);
    let made = core.create_event(planning(None)).await.unwrap();
    assert_eq!(made.calendar_id, Some(2));
    assert_eq!(made.organizer.as_deref(), Some("me@calendar.example"));
    core.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendars SET read_only = 1 WHERE id = 2", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut alone = planning(None);
    alone.attendees.clear();
    let made = core.create_event(alone).await.unwrap();
    assert_eq!(made.calendar_id, None);
}

/// An event that someone else cancelled is taken only out of a calendar
/// where the user may write all events.
#[tokio::test]
async fn a_cancelled_event_leaves_a_calendar_the_user_may_write() {
    let cancelled = EVENT.replace("SUMMARY:", "STATUS:CANCELLED\r\nSUMMARY:");
    for (rights, removable) in [(READS, false), (WRITES_OWN, false), (WRITES_ALL, true)] {
        let (_temp, core, id) = core_on_shared_mailbox(&cancelled, rights).await;
        let event = listed(&core, id).await;
        assert!(!event.editable && !event.deletable);
        assert_eq!(event.removable, removable, "{rights:?}");
    }
    for (raw, read_only, removable) in [
        (cancelled.as_str(), 0, true),
        (cancelled.as_str(), 1, false),
        (EVENT, 0, false),
    ] {
        let (_temp, core, id) = core(raw).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute("UPDATE calendars SET read_only = ?1", [read_only])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(listed(&core, id).await.removable, removable, "{raw}");
    }
}

/// Who may write only their own events in someone else's calendar deletes
/// those they made, and who may write all of them anyone's.
#[tokio::test]
async fn events_in_a_shared_calendar_are_deleted_as_its_owner_lets_the_user() {
    let refusal = "you don't have permission to delete this event";
    let plain = plain_event();
    let daily = plain.replace("SUMMARY:", "RRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:");
    for (shared, rights, own, others) in [
        (Shared::Mailbox, READS, false, false),
        (Shared::Mailbox, WRITES_OWN, true, false),
        (Shared::Mailbox, WRITES_ALL, true, true),
        (Shared::Calendar, READS, false, false),
        (Shared::Calendar, WRITES_OWN, true, false),
        (Shared::Calendar, WRITES_ALL, true, true),
    ] {
        for raw in [EVENT, plain.as_str(), daily.as_str()] {
            for made_here in [false, true] {
                let (_temp, core, id) = core_on_shared(shared, raw, rights).await;
                let local = i64::from(made_here);
                core.calendar_db
                    .write(move |conn| {
                        conn.execute("UPDATE calendar_events SET is_local = ?1", [local])?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                // A meeting is the owner's, whoever made it.
                let allowed = others || (own && made_here && raw != EVENT);
                let case = format!("{shared:?} {rights:?}, made here {made_here}: {raw}");
                assert_eq!(listed(&core, id).await.deletable, allowed, "{case}");
                if raw.contains("RRULE") {
                    let first = listed(&core, id).await.starts_at;
                    let deleted = core.delete_occurrence(id, first).await;
                    assert_eq!(deleted.is_ok(), allowed, "{case} {deleted:?}");
                }
                let deleted = core.delete_event(id, false).await;
                assert_eq!(
                    deleted.map_err(|error| error.to_string()),
                    if allowed { Ok(()) } else { Err(refusal.into()) },
                    "{case}"
                );
            }
        }
    }
}

/// Someone else's private event comes with its time alone, which only they
/// change. One that has no title is told apart, and a team's shows in full.
#[tokio::test]
async fn private_events_of_someone_else_are_theirs_alone() {
    use serde_json::json;
    let untitled = plain_event().replace("SUMMARY:Appointment\r\n", "");
    for (object, private) in [
        (json!({"privacy": "private"}), true),
        // A value the app doesn't know is to be taken for private (draft
        // jscalendarbis section 3.4.3).
        (json!({"privacy": "example.com:hidden"}), true),
        (json!({"privacy": "public"}), false),
        (json!({}), false),
        (json!({"privacy": "private", "description": "Notes"}), false),
    ] {
        let (_temp, core, id) = core_on_shared_mailbox(&untitled, WRITES_ALL).await;
        let stored = object.to_string();
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO jmap_calendar_events
                         (connection_id, remote_id, uid, calendar_ids, object)
                     VALUES (1, 'e1', 'appointment@calendar.example', '[\"b\"]', ?1)",
                    [stored],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let event = listed(&core, id).await;
        assert_eq!(event.private, private, "{object}");
        assert_eq!(event.editable, !private, "{object}");
        assert_eq!(event.deletable, !private, "{object}");
        let edited = core.update_event(edit(&event)).await;
        assert_eq!(edited.is_ok(), !private, "{object} {edited:?}");
        let reminders = core.event_reminder_choice(id, None).await.unwrap();
        assert_eq!(reminders.changeable, !private, "{object}");
        let chosen = core.choose_event_reminders(id, None, vec![5]).await;
        assert_eq!(chosen.is_ok(), !private, "{object} {chosen:?}");
        // The user's own is theirs to change, whomever they hide it from.
        core.calendar_db
            .write(|conn| {
                conn.execute("UPDATE calendars SET shared_in = 0", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let event = listed(&core, id).await;
        assert!(!event.private && event.editable, "{object}");
        // Nor is someone else's the user's to answer, or to take out of the
        // calendar, when a mail tells more of it.
        core.calendar_db
            .write(|conn| {
                conn.execute_batch(
                    "UPDATE calendars SET shared_in = 1;
                     UPDATE calendar_events
                     SET summary = 'Dinner', organizer = 'carol@elsewhere.example',
                         attendees_json = '[{\"email\":\"owner@calendar.example\"}]';",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let event = listed(&core, id).await;
        assert!(event.invited, "{object}");
        assert_eq!(event.private, private, "{object}");
        assert_eq!(event.answerable, !private, "{object}");
        let answered = core.rsvp_event(accepting(id)).await;
        assert_eq!(answered.is_ok(), !private, "{object} {answered:?}");
        let deleted = core.delete_event(id, false).await;
        assert_eq!(deleted.is_ok(), !private, "{object} {deleted:?}");
    }
}

#[tokio::test]
async fn mail_a_jmap_server_refused_to_send_goes_from_here() {
    use crate::calendar_mail::{Cancelled, OwedMail, owe};
    let (_temp, core, _) = core_on_jmap().await;
    let event = core.create_event(planning(Some(1))).await.unwrap();
    let id = event.id;
    // The server took the meeting, an edit of it and the deletion of
    // another without telling the guests, as it refused to.
    let deleted = Cancelled {
        summary: Some("Retro".into()),
        ..Cancelled::of(&event, "retro@this.device", 3)
    };
    core.calendar_db
        .write(move |conn| {
            owe(conn, 1, &OwedMail::Invitation { event_id: id })?;
            owe(
                conn,
                1,
                &OwedMail::Update {
                    event_id: id,
                    occurrence: None,
                },
            )?;
            owe(conn, 1, &OwedMail::Cancellation(deleted))
        })
        .await
        .unwrap();
    core.bus.emit(crate::events::CoreEvent::CalendarMailOwed);
    // Each once.
    assert_eq!(owed_mail_ended(&core).await, ["done", "done", "done"]);
    let sent = mailed(&core).await;
    let subjects = sent
        .iter()
        .map(|(_, subject, _)| subject.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        subjects,
        [
            "Invitation: Planning",
            "Updated invitation: Planning",
            "Cancelled: Retro"
        ]
    );
    for (to, _, calendar) in &sent[..2] {
        assert!(to.contains("guest@elsewhere.example"), "{to}");
        assert!(!to.contains("owner@calendar.example"), "{to}");
        assert!(calendar.contains("METHOD:REQUEST"), "{calendar}");
    }
    let (to, _, cancellation) = &sent[2];
    assert!(to.contains("guest@elsewhere.example"), "{to}");
    assert!(!to.contains("owner@calendar.example"), "{to}");
    assert!(cancellation.contains("METHOD:CANCEL"), "{cancellation}");
    assert!(
        cancellation.contains("UID:retro@this.device"),
        "{cancellation}"
    );
    assert!(cancellation.contains("SEQUENCE:4"), "{cancellation}");
    // Nothing is owed of a meeting deleted since.
    core.delete_event(id, false).await.unwrap();
    core.calendar_db
        .write(move |conn| owe(conn, 1, &OwedMail::Invitation { event_id: id }))
        .await
        .unwrap();
    core.bus.emit(crate::events::CoreEvent::CalendarMailOwed);
    owed_mail_ended(&core).await;
    assert_eq!(mailed(&core).await.len(), 3);
}

#[tokio::test]
async fn a_meeting_link_in_the_text_follows_the_event() {
    const ROOM: &str = "https://meet.jit.si/plan-room";
    const OTHER: &str = "https://meet.jit.si/other-room";
    let (_temp, core, _) = core(EVENT).await;
    let event = core
        .create_event(CreateEventArgs {
            account_id: 1,
            calendar_id: None,
            summary: "Plan".into(),
            description: None,
            location: Some(ROOM.into()),
            join_url: None,
            starts_at: 1_800_000_000_000,
            ends_at: 1_800_003_600_000,
            all_day: false,
            attendees: vec![],
            url: None,
        })
        .await
        .unwrap();
    assert_eq!(event.join_url.as_deref(), Some(ROOM));
    let id = event.id;
    let copy = || async {
        let row = core
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, id))
            .await
            .unwrap()
            .unwrap();
        caldav::push::build_put_body(&row, None)
    };
    let body = copy().await;
    assert_eq!(body.matches(ROOM).count(), 1, "{body}");
    core.calendar_db
        .write({
            let body = body.clone();
            move |conn| repo::calendar::set_ical_raw(conn, id, &body)
        })
        .await
        .unwrap();

    // The form hands back the link the event had.
    for (location, description, link) in [
        (Some(OTHER), None, Some(OTHER)),
        (Some("Room 4"), Some(format!("Join at {ROOM}.")), Some(ROOM)),
        (Some("Room 4"), None, None),
    ] {
        let mut args = unchanged_edit(&listed(&core, id).await);
        args.location = location.map(str::to_owned);
        args.description = description;
        let edited = core.update_event(args).await.unwrap();
        assert_eq!(edited.join_url.as_deref(), link);
        assert_eq!(listed(&core, id).await.join_url.as_deref(), link);
        let body = copy().await;
        assert!(
            !body.contains("CONFERENCE") && !body.contains("URL:"),
            "{body}"
        );
        assert_eq!(
            calendar::parse_ics(&body)[0].join_url.as_deref(),
            link,
            "as other devices read it: {body}"
        );
    }

    // A link of its own stays, whatever the text says.
    let own = "https://zoom.us/j/123456789";
    let mut args = unchanged_edit(&listed(&core, id).await);
    args.join_url = Some(own.into());
    core.update_event(args).await.unwrap();
    let mut args = unchanged_edit(&listed(&core, id).await);
    args.location = Some(ROOM.into());
    let edited = core.update_event(args).await.unwrap();
    assert_eq!(edited.join_url.as_deref(), Some(own));
    assert!(copy().await.contains(own));
}

#[tokio::test]
async fn a_meeting_link_in_the_text_of_one_occurrence_is_its_own() {
    const ROOM: &str = "https://meet.jit.si/plan-room";
    let raw = EVENT.replace(
        "SUMMARY:Appointment",
        "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
    );
    let (_temp, core, _) = core(&raw).await;
    let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
    let mut args = unchanged_edit(&events[1]);
    args.occurrence = events[1].recurrence_id;
    args.location = Some(ROOM.into());
    core.update_event(args).await.unwrap();
    let links: Vec<_> = core
        .list_events(0, 2_000_000_000_000)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.join_url)
        .collect();
    assert_eq!(links, [None, Some(ROOM.to_owned()), None]);
}

#[tokio::test]
async fn a_server_keeps_its_own_lines_of_a_link_the_text_has_too() {
    const ROOM: &str = "https://meet.google.com/abc-defg-hij";
    const OTHER: &str = "https://meet.jit.si/other-room";
    const NAMES: [&str; 5] = [
        "CONFERENCE",
        "X-GOOGLE-CONFERENCE",
        "X-MICROSOFT-SKYPETEAMSMEETINGURL",
        "X-MICROSOFT-ONLINEMEETINGCONFLINK",
        "URL",
    ];
    let conference = format!(
        "CONFERENCE;VALUE=URI;FEATURE=VIDEO:{ROOM}\r\nX-GOOGLE-CONFERENCE:{ROOM}\r\n\
         X-MICROSOFT-SKYPETEAMSMEETINGURL:{ROOM}\r\n\
         X-MICROSOFT-ONLINEMEETINGCONFLINK:conf:sip:owner@calendar.example\r\n"
    );
    for lines in [conference, format!("URL:{ROOM}\r\n")] {
        for scope in ["event", "series", "occurrence"] {
            let mut raw = EVENT.replace(
                "SUMMARY:Appointment\r\n",
                &format!("SUMMARY:Appointment\r\n{lines}DESCRIPTION:Join at {ROOM}\r\n"),
            );
            if scope != "event" {
                raw = raw.replace(
                    "SUMMARY:Appointment",
                    "SUMMARY:Appointment\r\nRRULE:FREQ=DAILY;COUNT=3",
                );
            }
            let (_temp, core, id) = core(&raw).await;
            let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
            let shown = events[usize::from(scope == "occurrence")].clone();
            let occurrence = shown.recurrence_id.filter(|_| scope == "occurrence");
            assert_eq!(shown.join_url.as_deref(), Some(ROOM));

            let mut args = unchanged_edit(&shown);
            args.occurrence = occurrence;
            args.description = Some("Bring the plans".into());
            args.location = Some(OTHER.into());
            core.update_event(args).await.unwrap();

            let row = core
                .calendar_db
                .read(move |conn| repo::calendar::sync_row_for(conn, id))
                .await
                .unwrap()
                .unwrap();
            let body = caldav::push::build_put_body(&row, None).replace("\r\n ", "");
            let edited = body
                .split("BEGIN:VEVENT")
                .find(|event| event.contains("Bring the plans"))
                .unwrap();
            assert!(edited.contains(OTHER), "{edited}");
            let kept: String = edited
                .split_inclusive("\r\n")
                .filter(|line| NAMES.contains(&line.split([';', ':']).next().unwrap()))
                .collect();
            assert_eq!(kept, lines, "{scope}: {body}");
            assert!(
                core.list_events(0, 2_000_000_000_000)
                    .await
                    .unwrap()
                    .iter()
                    .all(|event| event.join_url.as_deref() == Some(ROOM)),
                "{scope}"
            );
        }
    }
}

/// A meeting at 10:00 that names its time zone as Windows does, without the
/// zone's definition, and `more` lines.
fn in_windows_zone(more: &str) -> String {
    EVENT
        .replace(
            "DTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\n",
            &format!(
                "DTSTART;TZID=Pacific Standard Time:20270105T100000\r\n\
                 DTEND;TZID=Pacific Standard Time:20270105T110000\r\n{more}"
            ),
        )
        .replace("PARTSTAT=ACCEPTED", "PARTSTAT=NEEDS-ACTION")
}

/// The event `id` stored at 10:00 on a clock five hours ahead of UTC, as
/// before the names of Windows were known, and read again since.
async fn stored_by_another_clock(core: &Core, id: i64) {
    let start = calendar::parse_dt("20270105T050000Z").unwrap().0;
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET starts_at = ?2, ends_at = ?3 WHERE id = ?1",
                [id, start, start + 3_600_000],
            )?;
            repo::calendar::reread_windows_times(conn)
        })
        .await
        .unwrap();
}

/// The lines of the event `id` as it goes to its server, that begin with one
/// of `names`.
async fn lines_sent(core: &Core, id: i64, names: &'static [&'static str]) -> Vec<String> {
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
            let body = caldav::push::build_put_body(&row, None);
            Ok(body
                .lines()
                .filter(|line| names.iter().any(|name| line.starts_with(name)))
                .map(str::to_owned)
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_title_leaves_the_time_of_a_stored_event_in_a_windows_zone() {
    let (_temp, core, id) = core(&in_windows_zone("")).await;
    stored_by_another_clock(&core, id).await;
    let event = listed(&core, id).await;
    core.update_event(UpdateEventArgs {
        summary: "Another title".into(),
        ..unchanged_edit(&event)
    })
    .await
    .unwrap();
    assert_eq!(
        lines_sent(&core, id, &["DTSTART", "DTEND", "SUMMARY"]).await,
        [
            "SUMMARY:Another title",
            "DTSTART;TZID=Pacific Standard Time:20270105T100000",
            "DTEND;TZID=Pacific Standard Time:20270105T110000",
        ]
    );
}

#[tokio::test]
async fn a_deleted_date_of_a_stored_series_in_a_windows_zone_stays_deleted() {
    let raw = in_windows_zone(
        "RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         EXDATE;TZID=Pacific Standard Time:20270112T100000\r\n\
         EXDATE:20270119T050000Z\r\n",
    );
    let (_temp, core, id) = core(&raw).await;
    stored_by_another_clock(&core, id).await;
    let starts: Vec<i64> = core
        .list_events(0, 2_000_000_000_000)
        .await
        .unwrap()
        .iter()
        .map(|event| event.starts_at)
        .collect();
    let at = |value: &str| calendar::parse_dt(value).unwrap().0;
    // The third one was deleted here, by the time it had then.
    assert_eq!(starts, [at("20270105T180000Z"), at("20270126T180000Z")]);
}

#[tokio::test]
async fn a_waiting_change_of_a_stored_date_in_a_windows_zone_goes_to_that_date() {
    let raw = in_windows_zone("RRULE:FREQ=WEEKLY;COUNT=4\r\nEXDATE:20270119T050000Z\r\n");
    let (_temp, core, id) = core(&raw).await;
    let at = |value: &str| calendar::parse_dt(value).unwrap().0;
    let (second, third) = (at("20270112T050000Z"), at("20270119T050000Z"));
    core.calendar_db
        .write(move |conn| {
            for (occurrence, change) in [
                (
                    second,
                    Some(caldav::task::OccurrenceChange {
                        summary: Some("Only this one".into()),
                        ..Default::default()
                    }),
                ),
                (third, None),
            ] {
                let queued = caldav::task::QueuedOccurrence {
                    event_id: id,
                    occurrence,
                    change,
                    at: 1,
                    schedule: false,
                };
                repo::actions::enqueue(
                    conn,
                    1,
                    caldav::task::OCCURRENCE_KIND,
                    None,
                    None,
                    &serde_json::to_value(&queued)?,
                    None,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    stored_by_another_clock(&core, id).await;
    let waiting: Vec<i64> = core
        .calendar_db
        .read(|conn| repo::actions::waiting_occurrences(conn, 1))
        .await
        .unwrap()
        .iter()
        .map(|payload| payload["occurrence"].as_i64().unwrap())
        .collect();
    assert_eq!(waiting, [at("20270112T180000Z"), at("20270119T180000Z")]);
}

#[tokio::test]
async fn a_longer_meeting_waiting_to_go_up_keeps_its_start_in_a_windows_zone() {
    let (_temp, core, id) = core(&in_windows_zone("")).await;
    // Made half an hour longer before the names of Windows were known.
    let start = calendar::parse_dt("20270105T100000").unwrap().0;
    core.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET starts_at = ?2, ends_at = ?3, dirty = 1,
                    edited_fields = 8 WHERE id = ?1",
                [id, start, start + 5_400_000],
            )?;
            repo::calendar::reread_windows_times(conn)
        })
        .await
        .unwrap();
    assert_eq!(
        lines_sent(&core, id, &["DTSTART", "DTEND"]).await,
        [
            "DTSTART;TZID=Pacific Standard Time:20270105T100000",
            "DTEND;TZID=Pacific Standard Time:20270105T113000",
        ]
    );
}
