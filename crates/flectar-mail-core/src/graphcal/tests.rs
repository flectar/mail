use super::*;
use crate::accounts::credentials::{CredentialStore, Slot};
use crate::caldav::task::QueuedOccurrence;
use crate::calendar::editor::EventEditorPatch;
use crate::graph::test_server::{MockGraph, Response};
use crate::models::UpdateEventArgs;
use serde_json::json;

/// The pull of a calendar, with no one to tell of what it finds.
async fn sync_calendar(
    db: &Db,
    token: &str,
    account_id: i64,
    calendar_id: i64,
    graph_cal_id: &str,
    pushes: &[PendingPush],
) -> Result<Pulled> {
    let bus = EventBus::new();
    super::sync_calendar(
        db,
        &bus,
        token,
        account_id,
        calendar_id,
        graph_cal_id,
        pushes,
    )
    .await
}

struct NoCredentials;
impl CredentialStore for NoCredentials {
    fn store(&self, _: i64, _: Slot, _: &str) -> Result<()> {
        Ok(())
    }
    fn load(&self, _: i64, _: Slot) -> Result<String> {
        Err(CoreError::Auth("no stored credential".into()))
    }
    fn delete(&self, _: i64, _: Slot) -> Result<()> {
        Ok(())
    }
    fn delete_all(&self, _: i64) -> Result<()> {
        Ok(())
    }
}

fn ms(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value)
        .unwrap()
        .timestamp_millis()
}

async fn core() -> (tempfile::TempDir, crate::Core) {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::config::Paths::for_tests(temp.path());
    paths.ensure().unwrap();
    Db::open(&paths.db_file())
        .unwrap()
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    let core =
        crate::Core::start_mail_ui_with_credentials(paths, std::sync::Arc::new(NoCredentials))
            .await
            .unwrap();
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 1, 'microsoft', 'https://graph.microsoft.com/v1.0');
             INSERT INTO calendars (id, account_id, connection_id, url, enabled, read_only)
             VALUES (1, 1, 1, 'calendar-1', 1, 0);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core)
}

fn event(id: &str, start: &str) -> serde_json::Value {
    json!({
        "id": id, "iCalUId": format!("{id}@outlook"), "type": "singleInstance",
        "subject": id, "start": {"dateTime": start, "timeZone": "UTC"},
        "end": {"dateTime": start, "timeZone": "UTC"},
        "organizer": {"emailAddress": {"address": "me@test.dev"}},
    })
}

async fn local_series(db: &Db) -> i64 {
    db.write(|conn| {
        let start = ms("2026-12-07T09:00:00Z");
        let id = repo::calendar::insert_local(
            conn,
            1,
            Some(1),
            "local-series@test",
            "Weekly",
            None,
            Some("Agenda"),
            None,
            None,
            "me@test.dev",
            &[],
            start,
            start + 3_600_000,
            false,
        )?;
        let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
        let raw = crate::caldav::push::build_put_body(&row, None);
        let raw = crate::calendar::editor::apply(
            &raw,
            &row.ical_uid,
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=4".into()),
                ..Default::default()
            },
        )?;
        conn.execute(
            "UPDATE calendar_events SET rrule = 'FREQ=WEEKLY;COUNT=4', ical_raw = ?2,
                 dirty = 1, edited_fields = ?3 WHERE id = ?1",
            rusqlite::params![id, raw, EditedFields::ALL.bits()],
        )?;
        Ok(id)
    })
    .await
    .unwrap()
}

/// An event of whole days in a calendar file.
const TRIP: &[u8] = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:trip@example.com\r\n\
        DTSTART;VALUE=DATE:20270601\r\nDTEND;VALUE=DATE:20270604\r\nSUMMARY:Trip\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

/// It as Outlook has it, with a UID of its own.
fn trip_there() -> serde_json::Value {
    let mut theirs = event("trip", "2027-06-01T00:00:00");
    theirs["subject"] = "Trip".into();
    theirs["isAllDay"] = true.into();
    theirs["end"]["dateTime"] = "2027-06-04T00:00:00".into();
    theirs
}

/// The answer to the creation of an imported event got lost, and the pull that
/// followed brought it under a UID of Outlook's own. Runs `change` on the two
/// of them while the first is on its way again, and gives the rows it leaves,
/// each as its id there, dirty and deleted, its title, the reminders chosen
/// for it and whether these are to be sent. A deletion of the other one is
/// then on the same list, after it. Nothing is deleted in Outlook.
async fn left_after(change: &str) -> Vec<String> {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let added = core.import_events(TRIP.to_vec(), Some(1)).await.unwrap();
    let mut mock = MockGraph::start(vec![
        Response {
            status: 502,
            body: json!({"error": {"code": "BadGateway"}}),
        },
        Response::json(json!({
            "value": [trip_there()],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/one",
        })),
        Response {
            status: 201,
            body: json!({"id": "trip"}),
        },
    ])
    .await;
    let up = async |pushes: Vec<PendingPush>| {
        let owner = Owner::Account(1);
        push_routed(db, owner, &mock.token, &pushes).await.unwrap()
    };
    assert!(up(pushes(db).await).await.1.is_some());
    sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    let mut waiting = pushes(db).await;
    assert_eq!(waiting.len(), 1);
    let change = change.to_owned();
    db.write(move |conn| Ok(conn.execute_batch(&change)?))
        .await
        .unwrap();
    waiting.extend(
        pushes(db)
            .await
            .into_iter()
            .filter(|push| push.row.deleted && push.row.event.id != added.added[0]),
    );
    assert_eq!(up(waiting).await, (true, None));
    mock.finish().await;
    db.read(|conn| {
        Ok(conn
            .prepare(
                "SELECT COALESCE(caldav_href, '-') || ' ' || dirty || deleted || ' '
                        || summary || ' ' || COALESCE(chosen_reminders, '')
                        || IIF(EXISTS (SELECT 1 FROM pending_actions
                                       WHERE kind = ?1
                                         AND json_extract(payload, '$.eventId') = event.id),
                               ' to send', '')
                 FROM calendar_events AS event ORDER BY caldav_href IS NULL",
            )?
            .query_map([crate::caldav::task::REMINDERS_KIND], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_event_whose_creation_was_not_answered_stays_one() {
    assert_eq!(left_after("").await, ["trip 00 Trip "]);
    let edit = "UPDATE calendar_events SET summary = 'Edited', dirty = 1, edited_fields = 1
                WHERE caldav_href = 'trip'";
    assert_eq!(left_after(edit).await, ["trip 10 Edited "]);
}

/// A person who sees the event twice may delete either one.
#[tokio::test]
async fn of_an_event_there_twice_the_one_nobody_deleted_stays() {
    for one in ["caldav_href = 'trip'", "caldav_href IS NULL"] {
        let delete = format!("UPDATE calendar_events SET deleted = 1 WHERE {one}");
        assert_eq!(left_after(&delete).await, ["trip 00 Trip "], "{one}");
    }
}

#[tokio::test]
async fn an_event_there_twice_and_edited_twice_keeps_both_edits() {
    let edits = "UPDATE calendar_events
                 SET summary = IIF(caldav_href IS NULL, 'Mine', 'Edited'), dirty = 1,
                     edited_fields = 1";
    assert_eq!(
        left_after(edits).await,
        ["trip 10 Edited ", "- 00 Mine (conflict copy) "]
    );
}

#[tokio::test]
async fn an_event_there_twice_keeps_the_reminders_chosen_for_either() {
    let choice = "UPDATE calendar_events SET chosen_reminders = '[45]'
                  WHERE caldav_href = 'trip'";
    assert_eq!(left_after(choice).await, ["trip 00 Trip [45] to send"]);
}

/// An event of whole days reads the same from Outlook as from the file.
#[tokio::test]
async fn what_outlook_took_from_a_file_is_not_added_again() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let import = async || {
        let import = core.import_events(TRIP.to_vec(), Some(1)).await.unwrap();
        import.added.len()
    };
    assert_eq!(import().await, 1);
    let mut mock = MockGraph::start(vec![
        Response {
            status: 201,
            body: json!({"id": "trip"}),
        },
        Response::json(json!({
            "value": [trip_there()],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/one",
        })),
    ])
    .await;
    let pushed = push_routed(db, Owner::Account(1), &mock.token, &pushes(db).await).await;
    assert_eq!(pushed.unwrap(), (true, None));
    sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    mock.finish().await;
    let uid: String = db
        .read(|conn| {
            let uid = "SELECT ical_uid FROM calendar_events";
            Ok(conn.query_row(uid, [], |row| row.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(uid, "trip@outlook");
    assert_eq!(import().await, 0);
}

async fn pushes(db: &Db) -> Vec<PendingPush> {
    db.read(|conn| {
        let routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
        Ok(routes.pushes.into_values().flatten().collect())
    })
    .await
    .unwrap()
}

/// Outlook makes an event once for one id, and refuses another under it. An
/// event it deleted meanwhile is a new one.
#[tokio::test]
async fn an_event_sent_again_has_the_same_id_until_it_is_another() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let event = local_series(db).await;
    let failed = || Response {
        status: 500,
        body: json!({"error": {"code": "InternalServerError"}}),
    };
    let made = |id: &str| Response {
        status: 201,
        body: json!({"id": id}),
    };
    let mut mock = MockGraph::start(vec![failed(), failed(), made("first"), made("second")]).await;
    let owner = Owner::Account(1);
    let up = async |pushes: Vec<PendingPush>| {
        push_routed(db, owner, &mock.token, &pushes).await.unwrap()
    };
    up(pushes(db).await).await;
    up(pushes(db).await).await;
    db.write(move |conn| {
        conn.execute(
            "UPDATE calendar_events SET summary = 'Edited' WHERE id = ?1",
            [event],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    up(pushes(db).await).await;

    // Brought back before its deletion goes out, it stays in Outlook.
    db.write(move |conn| repo::calendar::mark_deleted(conn, event))
        .await
        .unwrap();
    let deletion = pushes(db).await;
    assert!(deletion[0].row.deleted);
    db.write(move |conn| {
        conn.execute(
            "UPDATE calendar_events SET deleted = 0, dirty = 1 WHERE id = ?1",
            [event],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(up(deletion).await, (true, None));
    // Brought back while its deletion is on its way, it is a new event.
    db.write(move |conn| repo::calendar::deleted_on_server(conn, event))
        .await
        .unwrap();
    up(pushes(db).await).await;

    let requests = mock.finish().await;
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["POST", "POST", "POST", "POST"]);
    let id = |n: usize| requests[n].body["transactionId"].as_str().unwrap();
    assert_eq!(id(0).len(), 36);
    assert_eq!(id(0), id(1));
    assert_ne!(id(1), id(2));
    assert_ne!(id(2), id(3));
    let row = db
        .read(move |conn| repo::calendar::sync_row_for(conn, event))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.caldav_href.as_deref(), Some("second"));
}

#[tokio::test]
async fn graph_series_keeps_default_reminder_and_patches_only_the_edited_category() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    let pushes = core
        .calendar_db
        .read(|conn| {
            let mut routes = crate::caldav::route::pending(conn, 1, &[15], &Default::default())?;
            Ok(routes.pushes.remove(&1).unwrap())
        })
        .await
        .unwrap();
    let mut regular = event("occurrence-one", "2026-12-07T09:00:00");
    regular["type"] = "occurrence".into();
    regular["seriesMasterId"] = "created-master".into();
    regular["originalStart"] = "2026-12-07T09:00:00Z".into();
    regular["end"]["dateTime"] = "2026-12-07T10:00:00".into();
    regular["isReminderOn"] = true.into();
    regular["reminderMinutesBeforeStart"] = 15.into();
    regular["subject"] = "New title on Outlook".into();
    regular["body"] = json!({"contentType":"text","content":"New agenda on Outlook"});
    let mut mock = MockGraph::start(vec![
        Response::json(json!({"id":"created-master"})),
        Response::json(json!({"value":[regular],
            "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/series"})),
        Response::json(json!({"id":"created-master"})),
    ])
    .await;
    push_row(
        &core.calendar_db,
        Owner::Account(1),
        &mock.token,
        &pushes[0],
    )
    .await
    .unwrap();
    assert_eq!(
        core.event_reminder_choice(master, None)
            .await
            .unwrap()
            .minutes,
        vec![15]
    );
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let opened = core
        .list_events(ms("2026-12-01T00:00:00Z"), ms("2026-12-09T00:00:00Z"))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(opened.id, master);
    let minutes = core
        .event_reminder_choice(master, opened.recurrence_id)
        .await
        .unwrap()
        .minutes;
    core.update_event_with_details(
        UpdateEventArgs {
            event_id: master,
            summary: opened.summary.unwrap(),
            description: opened.description,
            location: opened.location,
            join_url: opened.join_url,
            starts_at: opened.starts_at,
            ends_at: opened.ends_at,
            all_day: false,
            attendees: vec![],
            notify: false,
            occurrence: opened.recurrence_id,
            series: true,
        },
        EventEditorPatch {
            categories: Some(vec!["Green".into()]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    push(&core.calendar_db, &mock.token).await;
    let requests = mock.finish().await;
    assert_eq!(requests[0].body["reminderMinutesBeforeStart"], 15);
    assert_eq!(minutes, vec![15]);
    assert_eq!(requests[2].body, json!({"categories":["Green"]}));
}

async fn push(db: &Db, token: &str) {
    let pushes = db
        .read(|conn| {
            let mut routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
            Ok(routes.pushes.remove(&1).unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pushes.len(), 1);
    push_row(db, Owner::Account(1), token, &pushes[0])
        .await
        .unwrap();
}

#[tokio::test]
async fn sync_errors_name_neither_the_event_nor_the_calendar_id() {
    let (_temp, core) = core().await;
    local_series(&core.calendar_db).await;
    let pushes = core
        .calendar_db
        .read(|conn| {
            let mut routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
            Ok(routes.pushes.remove(&1).unwrap())
        })
        .await
        .unwrap();
    let failed = || Response {
        status: 500,
        body: json!({"error": {"code": "InternalServerError"}}),
    };
    let mut mock = MockGraph::start(vec![failed(), failed(), failed()]).await;

    // The calendar has no name. First the upload fails, then the pull too.
    let mut errors = Vec::new();
    for pushes in [&pushes[..], &[]] {
        let synced = sync_connection(
            &core.calendar_db,
            &EventBus::new(),
            &mock.token,
            1,
            1,
            pushes,
        )
        .await;
        errors.push(synced.unwrap().calendar_error.unwrap());
    }
    mock.finish().await;
    assert!(
        errors[0].starts_with("Could not upload an event (network error: graph "),
        "{errors:?}"
    );
    assert!(
        errors[1].starts_with("network error: graph delta failed (500)"),
        "{errors:?}"
    );
    for error in &errors {
        assert!(!error.contains("Weekly"), "{error}");
        assert!(!error.contains("calendar-1"), "{error}");
    }
}

#[tokio::test]
async fn oversized_editor_metadata_does_not_block_delta_progress() {
    let (_temp, core) = core().await;
    let html = format!("<p>{}</p>", "long notes ".repeat(30_000));
    assert!(html.len() > 256 * 1024);
    let categories = (0..40).map(|i| format!("Category {i}")).collect::<Vec<_>>();
    let mut large = event_in("large", 5);
    large["body"] = json!({"contentType": "html", "content": html});
    large["categories"] = json!(categories);
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [large],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/second",
        })),
        Response::json(json!({
            "value": [event("later", "2026-12-08T09:00:00")],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/completed",
        })),
        Response::json(json!({
            "value": [{"id":"large", "@removed":{"reason":"deleted"}},
                event("newest", "2026-12-09T09:00:00")],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/newest",
        })),
    ])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(move |conn| {
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2, "the later page must be applied too");
            let large = rows
                .iter()
                .find(|row| row.summary.as_deref() == Some("large"))
                .unwrap();
            let row = repo::calendar::sync_row_for(conn, large.id)?.unwrap();
            let details = crate::calendar::editor::read(
                row.ical_raw.as_deref().unwrap(),
                &row.ical_uid,
                None,
            );
            assert_eq!(details.categories.len(), 40);
            assert_eq!(details.html.as_deref(), Some(html.as_str()));
            assert_eq!(
                repo::caldav::sync_state(conn, 1)?.1.as_deref(),
                Some("https://graph.microsoft.com/v1.0/delta/completed")
            );
            Ok(())
        })
        .await
        .unwrap();
    let fresh = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap()
        .new_events;
    assert_eq!(fresh.len(), 1, "a subsequent delta still advances");
    core.calendar_db
        .read(|conn| {
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter()
                    .any(|row| row.summary.as_deref() == Some("newest"))
            );
            assert!(
                !rows
                    .iter()
                    .any(|row| row.summary.as_deref() == Some("large"))
            );
            assert_eq!(
                repo::caldav::sync_state(conn, 1)?.1.as_deref(),
                Some("https://graph.microsoft.com/v1.0/delta/newest")
            );
            Ok(())
        })
        .await
        .unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].path, "/v1.0/pages/second");
    assert_eq!(requests[2].path, "/v1.0/delta/completed");
    assert!(
        requests[0]
            .headers
            .contains("outlook.body-content-type=\"html\"")
    );
}

#[tokio::test]
async fn failed_next_link_keeps_the_last_complete_delta_token_and_replays_safely() {
    let (_temp, core) = core().await;
    core.calendar_db
        .write(|conn| {
            repo::caldav::set_sync_state(
                conn,
                1,
                Some(&(now_ms() + WINDOW_FUTURE_MS).to_string()),
                Some("https://graph.microsoft.com/v1.0/delta/last-complete"),
                1234,
            )
        })
        .await
        .unwrap();
    let first_page = json!({
        "value": [event("first-page", "2026-12-07T09:00:00")],
        "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/retry-second",
    });
    let second_page = json!({
        "value": [event("second-page", "2026-12-08T09:00:00")],
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/now-complete",
    });
    let mut mock = MockGraph::start(vec![
        Response::json(first_page.clone()),
        Response {
            status: 500,
            body: json!({
                "error":{"code":"InternalServerError", "message":"nextLink failed"},
                "value":[event("must-not-apply", "2026-12-09T09:00:00")],
                "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/must-not-save",
            }),
        },
        Response::json(first_page),
        Response::json(second_page),
    ])
    .await;
    let error = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::Network(_)));
    assert!(error.to_string().contains("500"));
    core.calendar_db
        .read(|conn| {
            assert_eq!(
                repo::caldav::sync_state(conn, 1)?.1.as_deref(),
                Some("https://graph.microsoft.com/v1.0/delta/last-complete"),
                "an incomplete page chain must not checkpoint its next/delta links"
            );
            assert_eq!(
                repo::caldav::get_calendar(conn, 1)?.unwrap().last_synced_at,
                Some(1234)
            );
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(
                rows.len(),
                1,
                "the failed response's values must not be applied"
            );
            assert_eq!(rows[0].summary.as_deref(), Some("first-page"));
            Ok(())
        })
        .await
        .unwrap();
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(|conn| {
            assert_eq!(
                repo::caldav::sync_state(conn, 1)?.1.as_deref(),
                Some("https://graph.microsoft.com/v1.0/delta/now-complete")
            );
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2, "replaying page one must not duplicate it");
            assert!(
                rows.iter()
                    .any(|row| row.summary.as_deref() == Some("first-page"))
            );
            assert!(
                rows.iter()
                    .any(|row| row.summary.as_deref() == Some("second-page"))
            );
            assert!(
                !rows
                    .iter()
                    .any(|row| row.summary.as_deref() == Some("must-not-apply"))
            );
            Ok(())
        })
        .await
        .unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|request| request.method == "GET"));
    assert_eq!(requests[0].path, "/v1.0/delta/last-complete");
    assert_eq!(requests[1].path, "/v1.0/pages/retry-second");
    assert_eq!(
        requests[2].path, "/v1.0/delta/last-complete",
        "the retry must resume from the last fully committed token"
    );
    assert_eq!(requests[3].path, "/v1.0/pages/retry-second");
}

#[tokio::test]
async fn locally_authored_graph_series_stays_editable_after_pull_and_patches_the_instance() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    let mut regular = event("occurrence-1", "2026-12-07T09:00:00");
    regular["type"] = "occurrence".into();
    regular["seriesMasterId"] = "created-master".into();
    regular["originalStart"] = "2026-12-07T09:00:00Z".into();
    regular["iCalUId"] = "same-uid-from-exchange".into();
    let mut exception = event("exception-2", "2026-12-15T12:00:00");
    exception["type"] = "exception".into();
    exception["seriesMasterId"] = "created-master".into();
    exception["originalStart"] = "2026-12-14T09:00:00Z".into();
    exception["iCalUId"] = "same-uid-from-exchange".into();
    exception["subject"] = "Moved on Outlook".into();
    exception["isReminderOn"] = true.into();
    exception["reminderMinutesBeforeStart"] = 20.into();
    exception["end"]["dateTime"] = "2026-12-15T13:00:00".into();
    let mut remote = regular.clone();
    remote["id"] = "unrelated-instance".into();
    remote["seriesMasterId"] = "someone-elses-master".into();
    remote["iCalUId"] = "local-series@test".into();
    let mut mock = MockGraph::start(vec![
        Response::json(json!({"id":"created-master"})),
        Response::json(json!({"value":[regular, exception, remote],
            "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/series"})),
        Response::json(json!({"id":"exception-2"})),
        Response::json(json!({"id":"created-master"})),
    ])
    .await;
    push(&core.calendar_db, &mock.token).await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let listed = core
        .list_events(ms("2026-12-01T00:00:00Z"), ms("2027-01-01T00:00:00Z"))
        .await
        .unwrap();
    let own = listed
        .iter()
        .filter(|event| event.id == master)
        .collect::<Vec<_>>();
    assert_eq!(
        own.len(),
        2,
        "real server instances, not local re-expansion"
    );
    assert!(
        own.iter()
            .all(|event| event.editable && event.is_local && event.rrule.is_some())
    );
    assert!(
        listed
            .iter()
            .any(|event| event.id != master && !event.editable && !event.is_local)
    );
    let moved = own
        .into_iter()
        .find(|event| event.summary.as_deref() == Some("Moved on Outlook"))
        .unwrap();
    let original = ms("2026-12-14T09:00:00Z");
    assert_eq!(moved.starts_at, ms("2026-12-15T12:00:00Z"));
    assert_eq!(moved.recurrence_id, Some(original));
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            assert_eq!(
                row.ical_uid, "local-series@test",
                "the master keeps its own UID"
            );
            let events = crate::calendar::parse_ics(row.ical_raw.as_deref().unwrap());
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.recurrence_id_ms.is_some())
                    .count(),
                1
            );
            assert!(events.iter().any(|event| event.uid == "local-series@test"
                && event.recurrence_id_ms == Some(original)
                && event.starts_at_ms == ms("2026-12-15T12:00:00Z")));
            let instance = repo::calendar::graph_occurrence_row(conn, &row, original)?.unwrap();
            assert_eq!(
                instance.ical_uid, "exception-2",
                "instances have unique UIDs despite shared iCalUId"
            );
            assert!(
                !instance.event.is_local,
                "only the proven master's list proxy gets edit rights"
            );
            Ok(())
        })
        .await
        .unwrap();
    core.update_event(UpdateEventArgs {
        event_id: master,
        summary: "Changed here".into(),
        description: moved.description.clone(),
        location: moved.location.clone(),
        join_url: moved.join_url.clone(),
        starts_at: moved.starts_at,
        ends_at: moved.ends_at,
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: Some(original),
        series: false,
    })
    .await
    .unwrap();
    let (row, queued) = core
        .calendar_db
        .read(move |conn| {
            let waiting = repo::actions::waiting_occurrences(conn, 1)?;
            assert_eq!(waiting.len(), 1);
            Ok((
                repo::calendar::sync_row_for(conn, master)?.unwrap(),
                serde_json::from_value::<QueuedOccurrence>(waiting.into_iter().next().unwrap())?,
            ))
        })
        .await
        .unwrap();
    assert!(
        change_occurrence(&core.calendar_db, &mock.token, 1, &row, &queued)
            .await
            .unwrap()
    );
    assert_eq!(
        core.event_reminder_choice(master, Some(original))
            .await
            .unwrap()
            .minutes,
        vec![20],
        "a subject-only PATCH keeps the moved instance's reminder"
    );
    core.update_event(UpdateEventArgs {
        event_id: master,
        summary: "Whole series renamed".into(),
        description: row.event.description.clone(),
        location: row.event.location.clone(),
        join_url: row.event.join_url.clone(),
        starts_at: row.event.starts_at,
        ends_at: row.event.ends_at,
        all_day: row.event.all_day,
        attendees: vec![],
        notify: false,
        occurrence: None,
        series: false,
    })
    .await
    .unwrap();
    push(&core.calendar_db, &mock.token).await;
    let requests = mock.finish().await;
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].body["recurrence"]["pattern"]["type"], "weekly");
    assert_eq!(requests[2].method, "PATCH");
    assert_eq!(requests[2].path, "/v1.0/me/events/exception-2");
    assert_eq!(
        requests[2].body,
        json!({"subject":"Changed here"}),
        "only the edited field"
    );
    assert_eq!(requests[3].method, "PATCH");
    assert_eq!(requests[3].path, "/v1.0/me/events/created-master");
    assert_eq!(requests[3].body, json!({"subject":"Whole series renamed"}));
}

#[tokio::test]
async fn all_day_graph_instances_keep_date_identity_without_inventing_editor_overrides() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    core.calendar_db
        .write(move |conn| {
            let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:local-series@test\r\n\
                DTSTART;VALUE=DATE:20261207\r\nDTEND;VALUE=DATE:20261208\r\n\
                SUMMARY:Weekly\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
            conn.execute(
                "UPDATE calendar_events SET starts_at = ?2, ends_at = ?3, all_day = 1,
                 ical_raw = ?4 WHERE id = ?1",
                rusqlite::params![
                    master,
                    ms("2026-12-07T00:00:00Z"),
                    ms("2026-12-08T00:00:00Z"),
                    raw
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let original = ms("2026-12-14T00:00:00Z");
    let html = "<p><b>Outlook occurrence notes</b></p>";
    let link = "https://meet.google.com/abc-defg-hij";
    let mut regular = event("all-day-regular", "2026-12-14T00:00:00");
    regular["type"] = "occurrence".into();
    regular["isAllDay"] = true.into();
    regular["end"]["dateTime"] = "2026-12-15T00:00:00".into();
    regular["seriesMasterId"] = "created-master".into();
    regular["originalStart"] = "2026-12-13T22:00:00Z".into();
    regular["body"] = json!({"contentType":"html", "content":html});
    regular["categories"] = json!(["Instance category"]);
    regular["onlineMeeting"] = json!({"joinUrl":link});
    let mut exception = regular.clone();
    exception["id"] = "all-day-exception".into();
    exception["type"] = "exception".into();
    exception["originalStart"] = "2026-12-20T22:00:00Z".into();
    exception["start"]["dateTime"] = "2026-12-22T00:00:00".into();
    exception["end"]["dateTime"] = "2026-12-23T00:00:00".into();
    exception["subject"] = "Moved all-day occurrence".into();
    let mut mock = MockGraph::start(vec![
        Response::json(json!({"id":"created-master"})),
        Response::json(json!({
            "value":[regular], "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/all-day-first",
        })),
        Response::json(json!({
            "value":[exception], "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/all-day-second",
        })),
        Response::json(json!({"id":"all-day-regular"})),
    ])
    .await;
    push(&core.calendar_db, &mock.token).await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let details = core
        .event_editor_details(master, Some(original))
        .await
        .unwrap();
    assert_eq!(details.categories, ["Instance category"]);
    assert_eq!(details.html.as_deref(), Some(html));
    assert!(
        !details.has_overrides,
        "temporarily merging a materialized ordinary instance must not invent an override"
    );
    assert!(
        !core
            .event_editor_details(master, None)
            .await
            .unwrap()
            .has_overrides
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            let instance = repo::calendar::graph_occurrence_row(conn, &row, original)?.unwrap();
            let raw = instance.ical_raw.as_deref().unwrap();
            assert!(raw.contains("RECURRENCE-ID;VALUE=DATE:20261214\r\n"));
            assert_eq!(raw.matches("RECURRENCE-ID").count(), 1);
            assert_eq!(raw.matches("X-MICROSOFT-SKYPETEAMSMEETINGURL").count(), 1);
            let stored = crate::calendar::parse_ics(raw).remove(0);
            assert_eq!(stored.recurrence_id_ms, Some(original));
            assert_eq!(stored.join_url.as_deref(), Some(link));
            assert!(
                crate::calendar::parse_ics(row.ical_raw.as_deref().unwrap())
                    .iter()
                    .all(|event| event.recurrence_id_ms.is_none()),
                "ordinary occurrences stay provider rows, not master overrides"
            );
            Ok(())
        })
        .await
        .unwrap();
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    assert!(
        core.event_editor_details(master, Some(original))
            .await
            .unwrap()
            .has_overrides,
        "the same ordinary instance must report real overrides elsewhere in its series"
    );
    let moved_original = ms("2026-12-21T00:00:00Z");
    let listed = core
        .list_events(ms("2026-12-01T00:00:00Z"), ms("2027-01-01T00:00:00Z"))
        .await
        .unwrap();
    let moved = listed
        .iter()
        .find(|event| event.id == master && event.recurrence_id == Some(moved_original))
        .unwrap();
    assert!(moved.all_day);
    assert_eq!(moved.starts_at, ms("2026-12-22T00:00:00Z"));
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            let raw = row.ical_raw.as_deref().unwrap();
            assert!(raw.contains("RECURRENCE-ID;VALUE=DATE:20261221\r\n"));
            assert_eq!(raw.matches("RECURRENCE-ID").count(), 1);
            Ok(())
        })
        .await
        .unwrap();
    let regular = listed
        .iter()
        .find(|event| event.id == master && event.recurrence_id == Some(original))
        .unwrap();
    core.update_event_with_details(
        UpdateEventArgs {
            event_id: master,
            summary: "Changed all-day instance".into(),
            description: regular.description.clone(),
            location: regular.location.clone(),
            join_url: regular.join_url.clone(),
            starts_at: regular.starts_at,
            ends_at: regular.ends_at,
            all_day: true,
            attendees: vec![],
            notify: false,
            occurrence: Some(original),
            series: false,
        },
        EventEditorPatch {
            categories: Some(vec!["Edited category".into()]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let queued = pending_occurrence_actions(&core.calendar_db)
        .await
        .remove(0);
    let queued: QueuedOccurrence = serde_json::from_value(queued.payload).unwrap();
    let row = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, master))
        .await
        .unwrap()
        .unwrap();
    assert!(
        change_occurrence(&core.calendar_db, &mock.token, 1, &row, &queued)
            .await
            .unwrap()
    );
    core.calendar_db
        .read(move |conn| {
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            let instance = repo::calendar::graph_occurrence_row(conn, &row, original)?.unwrap();
            let raw = instance.ical_raw.as_deref().unwrap();
            assert!(raw.contains("RECURRENCE-ID;VALUE=DATE:20261214\r\n"));
            assert_eq!(raw.matches("RECURRENCE-ID").count(), 1);
            Ok(())
        })
        .await
        .unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].body["isAllDay"], true);
    assert_eq!(requests[3].method, "PATCH");
    assert_eq!(requests[3].path, "/v1.0/me/events/all-day-regular");
    assert_eq!(
        requests[3].body,
        json!({
            "subject":"Changed all-day instance", "categories":["Edited category"],
        })
    );
}

#[test]
fn graph_event_copy_does_not_replace_component_endings_inside_folded_property_values() {
    let original = ms("2026-12-14T09:00:00Z");
    let summary = format!("{}END:VEVENT", "x".repeat(66));
    let description = "BEGIN:VALARM\nBEGIN:VEVENT\nEND:VEVENT\nEND:VALARM";
    let event = IcsEvent {
        uid: "folded-graph-instance".into(),
        summary: Some(summary.clone()),
        description: Some(description.into()),
        recurrence_id_ms: Some(original),
        starts_at_ms: original,
        ends_at_ms: Some(original + 3_600_000),
        join_url: Some("https://meet.google.com/abc-defg-hij".into()),
        ..Default::default()
    };
    let raw = graph_event_copy(&event, &Default::default()).unwrap();
    assert!(
        raw.contains("\r\n END:VEVENT\r\n"),
        "exercise a folded component-looking value"
    );
    assert_eq!(raw.matches("RECURRENCE-ID").count(), 1);
    assert_eq!(raw.matches("X-MICROSOFT-SKYPETEAMSMEETINGURL").count(), 1);
    assert_eq!(
        raw.lines().filter(|line| *line == "BEGIN:VEVENT").count(),
        1
    );
    assert_eq!(raw.lines().filter(|line| *line == "END:VEVENT").count(), 1);
    assert!(!raw.lines().any(|line| line == "BEGIN:VALARM"));
    let events = crate::calendar::parse_ics(&raw);
    assert_eq!(
        events.len(),
        1,
        "component text must remain data, never nested components"
    );
    assert_eq!(events[0].summary.as_deref(), Some(summary.as_str()));
    assert_eq!(events[0].description.as_deref(), Some(description));
    assert_eq!(events[0].uid, event.uid);
    assert_eq!(events[0].recurrence_id_ms, Some(original));
    assert_eq!(events[0].join_url, event.join_url);
}

#[tokio::test]
async fn precreate_occurrence_actions_wait_then_resolve_instances_and_send_patch_and_delete() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    let original = ms("2026-12-14T09:00:00Z");
    core.update_event(UpdateEventArgs {
        event_id: master,
        summary: "Before upload".into(),
        description: Some("Agenda".into()),
        location: None,
        join_url: None,
        starts_at: original,
        ends_at: Some(original + 3_600_000),
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: Some(original),
        series: false,
    })
    .await
    .unwrap();
    core.delete_occurrence(master, ms("2026-12-21T09:00:00Z"))
        .await
        .unwrap();
    let (queued, deleted) = core
        .calendar_db
        .read(move |conn| {
            let waiting = repo::actions::waiting_occurrences(conn, 1)?;
            assert_eq!(
                waiting.len(),
                2,
                "Graph must queue both overrides before create"
            );
            let mut queued = waiting
                .into_iter()
                .map(serde_json::from_value::<QueuedOccurrence>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            queued.sort_by_key(|queued| queued.occurrence);
            assert_eq!(queued[0].occurrence, original);
            assert!(queued[0].change.is_some());
            assert!(queued[1].change.is_none());
            Ok((queued.remove(0), queued.remove(0)))
        })
        .await
        .unwrap();
    let row = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, master))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        change_occurrence(&core.calendar_db, "unused", 1, &row, &queued).await,
        Err(CoreError::Offline)
    ));
    let mut mock = MockGraph::start(vec![
        Response::json(json!({"id":"created-master"})),
        Response::json(json!({"value": [], "@odata.nextLink":"https://graph.microsoft.com/v1.0/instances/second"})),
        Response::json(json!({"value":[{"id":"instance-before-pull", "originalStart":"2026-12-14T09:00:00Z"}]})),
        Response::json(json!({"id":"instance-before-pull"})),
        Response::json(json!({"value":[{"id":"delete-before-pull", "originalStart":"2026-12-21T09:00:00Z"}]})),
        Response { status: 204, body: serde_json::Value::Null },
    ]).await;
    push(&core.calendar_db, &mock.token).await;
    let row = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, master))
        .await
        .unwrap()
        .unwrap();
    change_occurrence(&core.calendar_db, &mock.token, 1, &row, &queued)
        .await
        .unwrap();
    change_occurrence(&core.calendar_db, &mock.token, 1, &row, &deleted)
        .await
        .unwrap();
    let requests = mock.finish().await;
    assert_eq!(
        requests[0].body["subject"], "Weekly",
        "create only sends master fields"
    );
    assert!(
        requests[1]
            .path
            .starts_with("/v1.0/me/events/created-master/instances?")
    );
    assert_eq!(requests[2].path, "/v1.0/instances/second");
    assert_eq!(requests[3].path, "/v1.0/me/events/instance-before-pull");
    assert_eq!(requests[3].body, json!({"subject":"Before upload"}));
    assert_eq!(requests[5].method, "DELETE");
    assert_eq!(requests[5].path, "/v1.0/me/events/delete-before-pull");
}

#[tokio::test]
async fn precreate_series_move_keeps_relocated_editor_patch_after_failed_master_post() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    let original = ms("2026-12-14T09:00:00Z");
    let relocated = ms("2026-12-14T10:00:00Z");
    let html = "<p><b>Occurrence notes</b></p>";
    let patch = EventEditorPatch {
        categories: Some(vec!["Occurrence category".into()]),
        html: Some(html.into()),
        ..Default::default()
    };
    let saved = UpdateEventArgs {
        event_id: master,
        summary: "Exception before upload".into(),
        description: Some("Occurrence notes".into()),
        location: None,
        join_url: None,
        starts_at: original,
        ends_at: Some(original + 3_600_000),
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: Some(original),
        series: false,
    };
    core.update_event_with_details(saved.clone(), patch.clone())
        .await
        .unwrap();
    let first = pending_occurrence_actions(&core.calendar_db).await;
    assert_eq!(first.len(), 1, "the initial pre-create edit must be queued");
    let first = first.into_iter().next().unwrap();
    let first_payload: QueuedOccurrence = serde_json::from_value(first.payload.clone()).unwrap();
    assert_eq!(first_payload.occurrence, original);
    assert_eq!(
        first_payload.change.as_ref().unwrap().editor.as_ref(),
        Some(&patch)
    );

    // Saving the same occurrence's fields for the series moves its clock one
    // hour. Its own title/body/categories must remain an occurrence override,
    // and its pending Graph action must follow the new recurrence identity.
    core.update_event(UpdateEventArgs {
        starts_at: relocated,
        ends_at: Some(relocated + 3_600_000),
        series: true,
        ..saved
    })
    .await
    .unwrap();
    let pending = pending_occurrence_actions(&core.calendar_db).await;
    assert_eq!(
        pending.len(),
        1,
        "moving an unuploaded series must not lose or duplicate its pending override"
    );
    let pending = pending.into_iter().next().unwrap();
    assert_ne!(
        pending.id, first.id,
        "the relocated action supersedes the old key"
    );
    let queued: QueuedOccurrence = serde_json::from_value(pending.payload.clone()).unwrap();
    assert_eq!(queued.event_id, master);
    assert_eq!(queued.occurrence, relocated);
    let change = queued.change.as_ref().unwrap();
    assert_eq!(change.summary.as_deref(), Some("Exception before upload"));
    assert_eq!(change.description.as_deref(), Some("Occurrence notes"));
    assert_eq!(change.starts_at, Some(relocated));
    assert_eq!(
        change.editor.as_ref(),
        Some(&patch),
        "requeueing must retain all queued editor fields"
    );
    let first_id = first.id;
    let before_post = core
        .calendar_db
        .read(move |conn| {
            assert_eq!(
                repo::actions::get(conn, first_id)?.unwrap().state,
                "cancelled"
            );
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            assert!(
                row.caldav_href.is_none(),
                "this must exercise the pre-create branch"
            );
            assert_eq!(row.event.starts_at, ms("2026-12-07T10:00:00Z"));
            assert_eq!(
                row.event.summary.as_deref(),
                Some("Weekly"),
                "the occurrence title must not replace the series title"
            );
            assert_eq!(row.event.description.as_deref(), Some("Agenda"));
            let events = crate::calendar::parse_ics(row.ical_raw.as_deref().unwrap());
            assert!(
                !events
                    .iter()
                    .any(|event| event.recurrence_id_ms == Some(original)),
                "the old recurrence key must be gone"
            );
            let exception = events
                .iter()
                .find(|event| event.recurrence_id_ms == Some(relocated))
                .unwrap();
            assert_eq!(exception.uid, "local-series@test");
            assert_eq!(exception.starts_at_ms, relocated);
            assert_eq!(
                exception.summary.as_deref(),
                Some("Exception before upload")
            );
            let details = crate::calendar::editor::read(
                row.ical_raw.as_deref().unwrap(),
                &row.ical_uid,
                Some(relocated),
            );
            assert_eq!(details.categories, vec!["Occurrence category"]);
            assert_eq!(details.html.as_deref(), Some(html));
            Ok(row)
        })
        .await
        .unwrap();

    let mut mock = MockGraph::start(vec![
        Response {
            status: 500,
            body: json!({"error":{"code":"InternalServerError", "message":"first master POST failed"}}),
        },
        Response::json(json!({"id":"created-master"})),
        Response::json(json!({"value":[{
            "id":"relocated-instance", "originalStart":"2026-12-14T10:00:00Z",
        }]})),
        Response::json(json!({"id":"relocated-instance"})),
    ]).await;
    let pushes = core
        .calendar_db
        .read(|conn| {
            let mut routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
            Ok(routes.pushes.remove(&1).unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pushes.len(), 1);
    let error = push_row(
        &core.calendar_db,
        Owner::Account(1),
        &mock.token,
        &pushes[0],
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CoreError::Network(_)));
    assert!(error.to_string().contains("500"));
    let pending_id = pending.id;
    let expected_payload = pending.payload.clone();
    core.calendar_db
        .read(move |conn| {
            let action = repo::actions::get(conn, pending_id)?.unwrap();
            assert_eq!(
                action.state, "pending",
                "a failed master create must not settle its occurrence"
            );
            assert_eq!(action.attempts, 0);
            assert_eq!(
                action.payload, expected_payload,
                "failure must retain the relocated key and metadata"
            );
            let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
            assert!(row.caldav_href.is_none());
            assert_eq!(row.ical_raw, before_post.ical_raw);
            assert_eq!(row.sequence, before_post.sequence);
            assert_eq!(row.edited, before_post.edited);
            assert!(
                repo::calendar::dirty_rows(conn, 1)?
                    .iter()
                    .any(|row| row.event.id == master)
            );
            Ok(())
        })
        .await
        .unwrap();
    push(&core.calendar_db, &mock.token).await;
    let row = core
        .calendar_db
        .read(move |conn| repo::calendar::sync_row_for(conn, master))
        .await
        .unwrap()
        .unwrap();
    assert!(
        change_occurrence(&core.calendar_db, &mock.token, 1, &row, &queued)
            .await
            .unwrap()
    );
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[0].path, "/v1.0/me/calendars/calendar-1/events");
    assert_eq!(
        requests[1].body, requests[0].body,
        "retry must send the same master intent"
    );
    assert_eq!(requests[1].body["subject"], "Weekly");
    assert_eq!(
        requests[1].body["body"],
        json!({"contentType":"text", "content":"Agenda"})
    );
    use chrono::TimeZone;
    let wall = |instant| {
        chrono::Local
            .timestamp_millis_opt(instant)
            .single()
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string()
    };
    let zone = crate::calendar::editor::time_zone(row.ical_raw.as_deref().unwrap(), &row.ical_uid)
        .unwrap();
    let windows = crate::calendar::editor::graph_time_zone(&zone).unwrap();
    assert_eq!(
        requests[1].body["start"]["dateTime"],
        wall(ms("2026-12-07T10:00:00Z"))
    );
    assert_eq!(requests[1].body["start"]["timeZone"], windows);
    assert_eq!(requests[2].method, "GET");
    let lookup =
        url::Url::parse(&format!("https://graph.microsoft.com{}", requests[2].path)).unwrap();
    assert_eq!(lookup.path(), "/v1.0/me/events/created-master/instances");
    assert!(
        lookup
            .query_pairs()
            .any(|(key, value)| key == "startDateTime" && value == "2026-12-13T10:00:00Z")
    );
    assert!(
        lookup
            .query_pairs()
            .any(|(key, value)| key == "endDateTime" && value == "2026-12-15T10:00:00Z")
    );
    assert_eq!(requests[3].method, "PATCH");
    assert_eq!(requests[3].path, "/v1.0/me/events/relocated-instance");
    assert_eq!(
        requests[3].body,
        json!({
            "subject":"Exception before upload",
            "body":{"contentType":"html", "content":html},
            "categories":["Occurrence category"],
            "isAllDay":false,
            "start":{"dateTime":"2026-12-14T10:00:00", "timeZone":"UTC"},
            "end":{"dateTime":"2026-12-14T11:00:00", "timeZone":"UTC"},
        }),
        "the real instance PATCH must carry the relocated change and retained editor metadata"
    );
}

async fn pending_occurrence_actions(db: &Db) -> Vec<repo::actions::PendingAction> {
    db.read(|conn| {
        let mut statement = conn.prepare(
            "SELECT id FROM pending_actions
             WHERE account_id = 1 AND kind = 'cal_occurrence' AND state = 'pending'
             ORDER BY id",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter()
            .map(|id| {
                repo::actions::get(conn, id)?
                    .ok_or_else(|| CoreError::NotFound("queued occurrence".into()))
            })
            .collect()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn html_anchor_meeting_link_survives_pull_and_editor_round_trip() {
    let (_temp, core) = core().await;
    let link = "https://meet.example.zoom.us/j/123?pwd=one&from=calendar";
    let html = "<p>Agenda</p><p><a href=\"https://meet.example.zoom.us/j/123?pwd=one&amp;from=calendar\">Join meeting</a></p>";
    let mut remote = event("html-meeting", "2026-12-07T09:00:00");
    remote["body"] = json!({"contentType":"html", "content":html});
    let mut mock = MockGraph::start(vec![Response::json(json!({
        "value":[remote], "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/html",
    }))])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(move |conn| {
            let event = repo::calendar::list_range(conn, 0, i64::MAX / 2)?.remove(0);
            assert_eq!(event.join_url.as_deref(), Some(link));
            assert_eq!(
                event.description.as_deref(),
                Some(format!("Agenda\nJoin meeting <{link}>").as_str()),
                "calendar descriptions preserve the destination of named HTML links"
            );
            let row = repo::calendar::sync_row_for(conn, event.id)?.unwrap();
            let details = crate::calendar::editor::read(
                row.ical_raw.as_deref().unwrap(),
                &row.ical_uid,
                None,
            );
            assert!(
                details.html.is_some(),
                "a matching plain/HTML pair must not look stale"
            );
            let mut outgoing = graph_event(&event, EditedFields::JOIN_URL);
            editor_fields(&mut outgoing, &row, EditedFields::JOIN_URL)?;
            assert_eq!(
                outgoing.body.as_deref(),
                details.html.as_deref(),
                "do not append an already linked meeting URL"
            );
            repo::calendar::reread_links(conn)?;
            assert_eq!(
                repo::calendar::get(conn, event.id)?
                    .unwrap()
                    .join_url
                    .as_deref(),
                Some(link)
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        mock.finish().await.len(),
        1,
        "link discovery must never fetch the href"
    );
}

#[tokio::test]
async fn recurring_occurrences_inherit_fields_from_same_page_series_master() {
    let (_temp, core) = core().await;
    let occurrence = json!({
        "id": "occ-1",
        "type": "occurrence",
        "seriesMasterId": "master-1",
        "iCalUId": "series-1@outlook",
        "start": {"dateTime": "2026-12-07T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-07T10:00:00", "timeZone": "UTC"},
    });
    let exception = json!({
        "id": "exc-1",
        "type": "exception",
        "seriesMasterId": "master-1",
        "iCalUId": "series-1@outlook",
        "subject": "Exception topic",
        "body": {"contentType": "text", "content": "Exception notes\n\nhttps://acme.zoom.us/j/123"},
        "isReminderOn": false,
        "start": {"dateTime": "2026-12-14T11:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-14T12:00:00", "timeZone": "UTC"},
    });
    let master = json!({
        "id": "master-1",
        "type": "seriesMaster",
        "iCalUId": "series-1@outlook",
        "subject": "Weekly sync",
        "body": {"contentType": "html", "content": "<p>Master agenda</p>"},
        "bodyPreview": "Master agenda",
        "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/series"},
        "location": {"displayName": "Room 42"},
        "organizer": {"emailAddress": {"address": "lead@test.dev"}},
        "attendees": [{"emailAddress": {"address": "alice@test.dev", "name": "Alice"}}],
        "isReminderOn": true,
        "reminderMinutesBeforeStart": 15,
        "categories": ["Work"],
        "start": {"dateTime": "2026-12-07T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-07T10:00:00", "timeZone": "UTC"},
    });
    let mut mock = MockGraph::start(vec![Response::json(json!({
        "value": [occurrence, exception, master],
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/recurring",
    }))])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(|conn| {
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2, "seriesMaster itself must not be stored");
            let sync_rows: Vec<_> = rows
                .iter()
                .map(|row| repo::calendar::sync_row_for(conn, row.id).map(Option::unwrap))
                .collect::<Result<_>>()?;

            let occ = sync_rows
                .iter()
                .find(|row| row.caldav_href.as_deref() == Some("occ-1"))
                .unwrap();
            assert_eq!(occ.event.summary.as_deref(), Some("Weekly sync"));
            assert_eq!(occ.event.location.as_deref(), Some("Room 42"));
            assert_eq!(occ.event.description.as_deref(), Some("Master agenda"));
            assert_eq!(
                occ.event.join_url.as_deref(),
                Some("https://teams.microsoft.com/l/meetup-join/series")
            );
            assert_eq!(occ.event.organizer.as_deref(), Some("lead@test.dev"));
            assert_eq!(occ.event.attendees.len(), 1);
            assert_eq!(occ.event.attendees[0].email, "alice@test.dev");
            let occ_reminder: Option<i64> = conn.query_row(
                "SELECT reminder_minutes FROM calendar_events WHERE id = ?1",
                [occ.event.id],
                |r| r.get(0),
            )?;
            assert_eq!(occ_reminder, Some(15));
            let occ_details = crate::calendar::editor::read(
                occ.ical_raw.as_deref().unwrap(),
                &occ.ical_uid,
                None,
            );
            assert_eq!(occ_details.categories, vec!["Work"]);

            let exc = sync_rows
                .iter()
                .find(|row| row.caldav_href.as_deref() == Some("exc-1"))
                .unwrap();
            assert_eq!(exc.event.summary.as_deref(), Some("Exception topic"));
            assert_eq!(exc.event.description.as_deref(), Some("Exception notes"));
            assert_eq!(
                exc.event.join_url.as_deref(),
                Some("https://acme.zoom.us/j/123")
            );
            assert_eq!(exc.event.location.as_deref(), Some("Room 42"));
            let exc_reminder: Option<i64> = conn.query_row(
                "SELECT reminder_minutes FROM calendar_events WHERE id = ?1",
                [exc.event.id],
                |r| r.get(0),
            )?;
            assert_eq!(
                exc_reminder, None,
                "explicit isReminderOn=false on exception must not inherit master reminder"
            );
            let exc_details = crate::calendar::editor::read(
                exc.ical_raw.as_deref().unwrap(),
                &exc.ical_uid,
                None,
            );
            assert!(
                exc_details.html.is_none(),
                "exception plain-text body must not inherit the master's HTML body"
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(mock.finish().await.len(), 1);
}

#[tokio::test]
async fn recurring_occurrences_inherit_from_series_master_on_later_page() {
    let (_temp, core) = core().await;
    let occ_v1 = json!({
        "id": "occ-page-1",
        "type": "occurrence",
        "seriesMasterId": "master-page-2",
        "iCalUId": "series-cross@outlook",
        "start": {"dateTime": "2026-12-08T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-08T10:00:00", "timeZone": "UTC"},
    });
    let exc_page_1 = json!({
        "id": "exc-page-1",
        "type": "exception",
        "seriesMasterId": "master-page-2",
        "iCalUId": "series-cross@outlook",
        "subject": "Custom page-1 exception",
        "start": {"dateTime": "2026-12-15T11:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-15T12:00:00", "timeZone": "UTC"},
    });
    let occ_v2 = json!({
        "id": "occ-page-1",
        "type": "occurrence",
        "seriesMasterId": "master-page-2",
        "iCalUId": "series-cross@outlook",
        "subject": "Updated on page 2",
        "start": {"dateTime": "2026-12-08T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-08T10:00:00", "timeZone": "UTC"},
    });
    let master = json!({
        "id": "master-page-2",
        "type": "seriesMaster",
        "iCalUId": "series-cross@outlook",
        "subject": "Cross-page standup",
        "location": {"displayName": "Room 9"},
        "start": {"dateTime": "2026-12-08T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-08T10:00:00", "timeZone": "UTC"},
    });
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [occ_v1, exc_page_1],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/second",
        })),
        Response::json(json!({
            "value": [master, occ_v2],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/cross-page",
        })),
    ])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(|conn| {
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2);
            let sync_rows: Vec<_> = rows
                .iter()
                .map(|row| repo::calendar::sync_row_for(conn, row.id).map(Option::unwrap))
                .collect::<Result<_>>()?;
            let occ = sync_rows
                .iter()
                .find(|row| row.caldav_href.as_deref() == Some("occ-page-1"))
                .unwrap();
            assert_eq!(
                occ.event.summary.as_deref(),
                Some("Updated on page 2"),
                "page 1 deferred copy must not overwrite page 2 update"
            );
            assert_eq!(occ.event.location.as_deref(), Some("Room 9"));
            let exc = sync_rows
                .iter()
                .find(|row| row.caldav_href.as_deref() == Some("exc-page-1"))
                .unwrap();
            assert_eq!(
                exc.event.summary.as_deref(),
                Some("Custom page-1 exception")
            );
            assert_eq!(exc.event.location.as_deref(), Some("Room 9"));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(mock.finish().await.len(), 2);
}

#[tokio::test]
async fn incremental_occurrence_without_master_in_delta_fetches_series_master() {
    let (_temp, core) = core().await;
    core.calendar_db
        .write(|conn| {
            repo::caldav::set_sync_state(
                conn,
                1,
                Some(&(now_ms() + WINDOW_FUTURE_MS).to_string()),
                Some("https://graph.microsoft.com/v1.0/delta/existing"),
                1000,
            )
        })
        .await
        .unwrap();
    let occ_a = json!({
        "id": "occ-inc-1",
        "type": "occurrence",
        "seriesMasterId": "master-inc",
        "iCalUId": "series-inc@outlook",
        "start": {"dateTime": "2026-12-09T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-09T10:00:00", "timeZone": "UTC"},
    });
    let occ_b = json!({
        "id": "occ-inc-2",
        "type": "occurrence",
        "seriesMasterId": "master-inc",
        "iCalUId": "series-inc@outlook",
        "start": {"dateTime": "2026-12-16T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-16T10:00:00", "timeZone": "UTC"},
    });
    let master = json!({
        "id": "master-inc",
        "type": "seriesMaster",
        "iCalUId": "series-inc@outlook",
        "subject": "Fetched master title",
        "start": {"dateTime": "2026-12-09T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-09T10:00:00", "timeZone": "UTC"},
    });
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [occ_a, occ_b],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/after-inc",
        })),
        Response::json(master),
    ])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    core.calendar_db
        .read(|conn| {
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter()
                    .all(|row| row.summary.as_deref() == Some("Fetched master title"))
            );
            Ok(())
        })
        .await
        .unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/v1.0/me/events/master-inc");
}

/// An occurrence comes without a zone and takes its series'. An event made here keeps the
/// zone it was given since, as Outlook goes on naming the one it was made in.
#[tokio::test]
async fn outlook_events_keep_their_time_zones() {
    let (_temp, core) = core().await;
    let event = |id: &str, kind: &str, zone: Option<&str>| {
        let mut event = json!({
            "id": id,
            "type": kind,
            "iCalUId": format!("{id}@outlook"),
            "subject": id,
            "start": {"dateTime": "2026-12-09T09:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-09T10:00:00", "timeZone": "UTC"},
        });
        if let Some(zone) = zone {
            event["originalStartTimeZone"] = zone.into();
            event["originalEndTimeZone"] = zone.into();
        }
        event
    };
    let mut occurrence = event("weekly-1", "occurrence", None);
    occurrence["seriesMasterId"] = "weekly".into();
    let page = json!({
        "value": [
            event("weekly", "seriesMaster", Some("Tokyo Standard Time")),
            occurrence,
            event("single", "singleInstance", Some("Eastern Standard Time")),
        ],
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/after",
    });
    let mock = MockGraph::start(vec![Response::json(page.clone()), Response::json(page)]).await;
    let zones = || async {
        core.calendar_db
            .read(|conn| {
                let mut zones = Vec::new();
                for event in repo::calendar::list_range(conn, 0, i64::MAX / 2)? {
                    let row = repo::calendar::sync_row_for(conn, event.id)?.unwrap();
                    let raw = row.ical_raw.unwrap();
                    let read = crate::calendar::editor::graph_event_details(&raw).zones;
                    zones.push((event.summary.unwrap(), read.unwrap().start));
                }
                zones.sort();
                Ok(zones)
            })
            .await
            .unwrap()
    };
    let named = |title: &str, zone: &str| (title.to_owned(), zone.to_owned());
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    assert_eq!(
        zones().await,
        [
            named("single", "America/New_York"),
            named("weekly-1", "Asia/Tokyo")
        ]
    );
    core.calendar_db
        .write(|conn| {
            conn.execute(
                "UPDATE calendar_events SET is_local = 1,
                     ical_raw = replace(ical_raw, 'America/New_York', 'Europe/Madrid')
                 WHERE caldav_href = 'single'",
                [],
            )?;
            repo::caldav::set_sync_state(conn, 1, None, None, 1000)
        })
        .await
        .unwrap();
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    assert_eq!(zones().await[0], named("single", "Europe/Madrid"));
}

#[tokio::test]
async fn incremental_master_lookup_handles_404_and_propagates_server_error() {
    let (_temp, core) = core().await;
    core.calendar_db
        .write(|conn| {
            repo::caldav::set_sync_state(
                conn,
                1,
                Some(&(now_ms() + WINDOW_FUTURE_MS).to_string()),
                Some("https://graph.microsoft.com/v1.0/delta/initial"),
                1000,
            )
        })
        .await
        .unwrap();

    let occ_404 = json!({
        "id": "occ-gone-master",
        "type": "occurrence",
        "seriesMasterId": "master-404",
        "iCalUId": "series-404@outlook",
        "start": {"dateTime": "2026-12-10T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-10T10:00:00", "timeZone": "UTC"},
    });
    let occ_500 = json!({
        "id": "occ-err-master",
        "type": "occurrence",
        "seriesMasterId": "master-500",
        "iCalUId": "series-500@outlook",
        "start": {"dateTime": "2026-12-11T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-11T10:00:00", "timeZone": "UTC"},
    });
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [occ_404],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/after-404",
        })),
        Response {
            status: 404,
            body: json!({"error": {"code": "ErrorItemNotFound"}}),
        },
        Response::json(json!({
            "value": [occ_500],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/must-not-commit",
        })),
        Response {
            status: 500,
            body: json!({"error": {"code": "InternalServerError"}}),
        },
    ])
    .await;

    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();

    let err = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Network(_)));

    core.calendar_db
        .read(|conn| {
            assert_eq!(
                repo::caldav::sync_state(conn, 1)?.1.as_deref(),
                Some("https://graph.microsoft.com/v1.0/delta/after-404"),
                "master lookup error must prevent advancing deltaLink"
            );
            let rows = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
            assert_eq!(
                rows.len(),
                1,
                "failed master lookup must not persist untitled row"
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(mock.finish().await.len(), 4);
}

fn weekly_master() -> serde_json::Value {
    json!({
        "id": "master", "type": "seriesMaster", "subject": "Weekly",
        "location": {"displayName": "Red room"},
        "body": {"contentType": "html", "content": "<a href='https://meet.google.com/abc-defg-hij'>Series notes</a>"},
        "bodyPreview": "Series notes",
        "organizer": {"emailAddress": {"address": "lead@calendar.example"}},
        "attendees": [{"emailAddress": {"address": "team@calendar.example"}}],
        "categories": ["Work"],
        "isReminderOn": true, "reminderMinutesBeforeStart": 15
    })
}

fn weekly_exception() -> serde_json::Value {
    json!({
        "id": "instance", "type": "exception", "subject": "Just this week",
        "changeKey": "version-1", "seriesMasterId": "master", "iCalUId": "instance@calendar.example",
        "originalStart": "2026-12-14T09:00:00Z",
        "start": {"dateTime": "2026-12-14T09:00:00", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-14T10:00:00", "timeZone": "UTC"}
    })
}

async fn stored_exception(db: &Db) -> (SyncRow, Option<i64>) {
    db.read(|conn| {
        let events = repo::calendar::list_range(conn, 0, i64::MAX / 2)?;
        assert_eq!(events.len(), 1);
        let row = repo::calendar::sync_row_for(conn, events[0].id)?.unwrap();
        let reminder = conn.query_row(
            "SELECT reminder_minutes FROM calendar_events WHERE id = ?1",
            [row.event.id],
            |r| r.get(0),
        )?;
        Ok((row, reminder))
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn recurring_exception_preserves_explicitly_empty_fields() {
    let (_temp, core) = core().await;
    let mut exception = weekly_exception();
    exception["location"] = json!({"displayName": ""});
    exception["organizer"] = json!(null);
    exception["attendees"] = json!([]);
    exception["categories"] = json!([]);
    exception["isReminderOn"] = json!(false);
    exception["body"] = json!({"contentType": "html", "content": ""});
    exception["bodyPreview"] = json!("");
    let mut mock = MockGraph::start(vec![Response::json(json!({
        "value": [weekly_master(), exception],
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/first"
    }))])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    assert_eq!(mock.finish().await.len(), 1);
    let (row, reminder) = stored_exception(&core.calendar_db).await;
    assert_eq!(row.event.summary.as_deref(), Some("Just this week"));
    assert_eq!(row.event.location, None);
    assert_eq!(row.event.organizer, None);
    assert_eq!(row.event.description, None);
    assert_eq!(row.event.join_url, None);
    assert!(row.event.attendees.is_empty());
    assert_eq!(reminder, None);
    let details = crate::calendar::editor::read(
        row.ical_raw.as_deref().unwrap(),
        &row.ical_uid,
        Some(ms("2026-12-14T09:00:00Z")),
    );
    assert!(details.categories.is_empty());
    assert!(details.html.as_deref().is_none_or(str::is_empty));
}

#[tokio::test]
async fn recurring_exception_replay_without_master_keeps_stored_values() {
    let (_temp, core) = core().await;
    let exception = weekly_exception();
    let mut revised = exception.clone();
    revised["changeKey"] = "version-2".into();
    revised["location"] = json!({"displayName": "Blue room"});
    let mut cleared = exception.clone();
    cleared.as_object_mut().unwrap().remove("changeKey");
    cleared["body"] = json!({"contentType": "text", "content": ""});
    cleared["attendees"] = json!([]);
    cleared["categories"] = json!([]);
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [weekly_master(), exception],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/first"
        })),
        Response::json(json!({
            "value": [exception],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/second"
        })),
        Response::json(json!({
            "value": [revised],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/third"
        })),
        Response::json(json!({
            "value": [cleared],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/fourth"
        })),
    ])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let (first, reminder) = stored_exception(&core.calendar_db).await;
    assert_eq!(first.event.location.as_deref(), Some("Red room"));
    assert_eq!(first.event.attendees.len(), 1);
    assert_eq!(
        first.event.join_url.as_deref(),
        Some("https://meet.google.com/abc-defg-hij")
    );
    assert_eq!(reminder, Some(15));
    let fresh = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap()
        .new_events;
    assert!(fresh.is_empty());
    let (replay, reminder) = stored_exception(&core.calendar_db).await;
    assert_eq!(replay.ical_raw, first.ical_raw);
    assert_eq!(replay.event.location, first.event.location);
    assert_eq!(replay.event.attendees.len(), 1);
    assert_eq!(reminder, Some(15));

    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let (updated, reminder) = stored_exception(&core.calendar_db).await;
    assert_eq!(updated.event.location.as_deref(), Some("Blue room"));
    assert_eq!(updated.event.attendees.len(), 1);
    assert_eq!(updated.event.description, first.event.description);
    assert_eq!(updated.event.join_url, first.event.join_url);
    assert_eq!(reminder, Some(15));
    let raw = updated.ical_raw.as_deref().unwrap();
    assert!(raw.contains("CATEGORIES:Work"));
    assert!(raw.contains("X-ALT-DESC"));

    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let (cleared, reminder) = stored_exception(&core.calendar_db).await;
    assert_eq!(cleared.event.location, updated.event.location);
    assert_eq!(cleared.event.description, None);
    assert_eq!(cleared.event.join_url, None);
    assert!(cleared.event.attendees.is_empty());
    assert_eq!(reminder, Some(15));
    let raw = cleared.ical_raw.as_deref().unwrap();
    assert!(!raw.contains("CATEGORIES:"));
    assert!(!raw.contains("X-ALT-DESC"));
    assert_eq!(mock.finish().await.len(), 4);
}

#[tokio::test]
async fn later_pages_can_remove_pending_instances_and_bring_a_series_back() {
    let (_temp, core) = core().await;
    let mut removed = weekly_exception();
    removed["id"] = "removed-instance".into();
    removed["seriesMasterId"] = "other-series".into();
    removed.as_object_mut().unwrap().remove("subject");
    let mut earlier = weekly_exception();
    earlier["id"] = "before-removal".into();
    earlier.as_object_mut().unwrap().remove("subject");
    let mut back = weekly_exception();
    back["subject"] = "".into();
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [removed, earlier],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/remove"
        })),
        Response::json(json!({
            "value": [
                {"id": "removed-instance", "@removed": {"reason": "deleted"}},
                {"id": "master", "@removed": {"reason": "deleted"}}
            ],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/return"
        })),
        Response::json(json!({
            "value": [back],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/done"
        })),
    ])
    .await;
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    // Neither a removed occurrence nor an explicitly blank subject needs a GET.
    assert_eq!(mock.finish().await.len(), 3);
    let (row, _) = stored_exception(&core.calendar_db).await;
    assert_eq!(row.caldav_href.as_deref(), Some("instance"));
    assert_eq!(row.event.summary, None);
}

/// `event` in `days` days.
fn event_in(id: &str, days: i64) -> serde_json::Value {
    let at = chrono::DateTime::from_timestamp_millis(now_ms() + days * DAY_MS).unwrap();
    event(id, &at.format("%Y-%m-%dT%H:%M:%S").to_string())
}

fn round(events: Vec<serde_json::Value>, link: &str) -> Response {
    Response::json(json!({
        "value": events,
        "@odata.deltaLink": format!("https://graph.microsoft.com/v1.0/delta/{link}"),
    }))
}

/// The ids of the events here, and the days left ahead in the window, to the
/// nearest one: the clock may stand still between two readings of it.
async fn held(db: &Db) -> (Vec<String>, Option<i64>) {
    db.read(|conn| {
        let ids = conn
            .prepare(
                "SELECT caldav_href FROM calendar_events
                 WHERE calendar_id = 1 AND deleted = 0 ORDER BY caldav_href",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let until = repo::caldav::sync_state(conn, 1)?.0;
        let left =
            until.map(|until| (until.parse::<i64>().unwrap() - now_ms() + DAY_MS / 2) / DAY_MS);
        Ok((ids, left))
    })
    .await
    .unwrap()
}

/// The window has `days` days left ahead, or isn't known, as in an account
/// from before it was noted.
async fn window_left(db: &Db, days: Option<i64>) {
    let until = days.map(|days| (now_ms() + days * DAY_MS).to_string());
    db.write(move |conn| {
        conn.execute("UPDATE calendars SET ctag = ?1", [until])?;
        Ok(())
    })
    .await
    .unwrap();
}

async fn change(db: &Db, sql: &'static str) {
    db.write(move |conn| Ok(conn.execute_batch(sql)?))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_window_moves_on_when_too_little_is_left_ahead() {
    // The last is from a clock that was months ahead.
    for left in [Some(364), None, Some(402)] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let mut mock = MockGraph::start(vec![
            round(vec![event_in("soon", 7)], "first"),
            round(vec![], "second"),
            round(vec![event_in("new", 8)], "third"),
            round(
                vec![
                    event_in("soon", 7),
                    event_in("new", 8),
                    event_in("far", 390),
                ],
                "fourth",
            ),
            round(vec![], "fifth"),
        ])
        .await;
        let sync = || async {
            sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
                .await
                .unwrap()
                .new_events
                .into_iter()
                .filter_map(|event| event.summary)
                .collect::<Vec<_>>()
        };
        assert_eq!(sync().await, Vec::<String>::new());
        assert_eq!(held(db).await, (vec!["soon".into()], Some(400)));

        // A window that isn't due stays.
        window_left(db, Some(366)).await;
        sync().await;
        assert_eq!(held(db).await, (vec!["soon".into()], Some(366)));

        window_left(db, left).await;
        // Of the new window's events, none is told of.
        assert_eq!(sync().await, ["new"]);
        let all = vec!["far".into(), "new".into(), "soon".into()];
        assert_eq!(held(db).await, (all, Some(400)));
        sync().await;
        let requests = mock.finish().await;
        let asked: Vec<&str> = requests
            .iter()
            .map(|request| request.path.as_str())
            .collect();
        assert!(asked[2].ends_with("/delta/second"), "{asked:?}");
        assert!(asked[3].contains("calendarView/delta?startDateTime="));
        assert!(asked[4].ends_with("/delta/fourth"), "{asked:?}");
        for request in &requests {
            let headers = &request.headers;
            assert!(headers.contains("outlook.body-content-type=\"html\""));
            assert!(headers.contains("odata.maxpagesize=50"));
        }
    }
}

/// An event as Microsoft 365 gives it, with UTC written in two ways at once
/// (#2235).
fn event_z(id: &str, kind: &str, start: i64, end: i64) -> serde_json::Value {
    let at = |ms: i64| {
        let at = chrono::DateTime::from_timestamp_millis(ms).unwrap();
        json!({
            "dateTime": at.format("%Y-%m-%dT%H:%M:%S.0000000Z").to_string(),
            "timeZone": "tzone://Microsoft/Utc",
        })
    };
    let mut event = event(id, "");
    event["type"] = kind.into();
    event["start"] = at(start);
    event["end"] = at(end);
    event
}

/// The events of the calendar by their id there, with their times and
/// whether they are all day.
async fn times_held(db: &Db) -> Vec<(String, i64, Option<i64>, bool)> {
    db.read(|conn| {
        Ok(conn
            .prepare(
                "SELECT caldav_href, starts_at, ends_at, all_day FROM calendar_events
                 WHERE calendar_id = 1 AND deleted = 0 ORDER BY caldav_href",
            )?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn events_come_in_with_outlooks_other_way_to_write_utc() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let day = (now_ms() / DAY_MS + 7) * DAY_MS;
    let (start, end) = (day + 34_200_000, day + 37_800_000);
    let single = event_z("single", "singleInstance", start, end);
    let mut whole_day = event_z("whole-day", "singleInstance", day, day + 2 * DAY_MS);
    whole_day["isAllDay"] = true.into();
    // A time that no one here can place is no reason to lose the others.
    let mut unknown = event_z("unknown", "singleInstance", start, end);
    unknown["start"] = json!({
        "dateTime": "2030-05-14T09:30:00.0000000", "timeZone": "tzone://Microsoft/Custom",
    });
    let master = event_z(
        "series",
        "seriesMaster",
        start - 70 * DAY_MS,
        end - 70 * DAY_MS,
    );
    let mut date = event_z("series-1", "occurrence", start, end);
    date["seriesMasterId"] = "series".into();
    let mut changed = event_z(
        "series-2",
        "exception",
        start + 8 * DAY_MS,
        end + 8 * DAY_MS,
    );
    changed["seriesMasterId"] = "series".into();
    changed["originalStart"] = chrono::DateTime::from_timestamp_millis(start + 7 * DAY_MS)
        .unwrap()
        .to_rfc3339()
        .into();
    let mut mock = MockGraph::start(vec![
        Response::json(json!({
            "value": [single, unknown, date],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/delta/next",
        })),
        round(vec![whole_day, changed, master], "first"),
        // A later change that can't be read leaves the event as it was.
        round(
            vec![{
                let mut moved = event_z("single", "singleInstance", start, end);
                moved["start"]["dateTime"] = "soon".into();
                moved
            }],
            "second",
        ),
        round(vec![], "third"),
    ])
    .await;
    let all = vec![
        ("series-1".to_owned(), start, Some(end), false),
        (
            "series-2".to_owned(),
            start + 8 * DAY_MS,
            Some(end + 8 * DAY_MS),
            false,
        ),
        ("single".to_owned(), start, Some(end), false),
        ("whole-day".to_owned(), day, Some(day + 2 * DAY_MS), true),
    ];
    for _ in 0..3 {
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
            .await
            .unwrap();
        assert_eq!(times_held(db).await, all);
    }
    let requests = mock.finish().await;
    for request in &requests {
        let asked = "outlook.timezone=\"UTC\"";
        assert!(request.headers.contains(asked), "{}", request.headers);
    }
    assert!(requests[2].path.ends_with("/delta/first"));
    assert!(requests[3].path.ends_with("/delta/second"));
}

/// The state an earlier version left: the dates of a series are here, and an
/// event of its own was left out. The update takes the delta link away.
#[tokio::test]
async fn events_left_out_before_come_in_with_the_next_whole_round() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let start = (now_ms() / DAY_MS + 7) * DAY_MS + 34_200_000;
    let end = start + 3_600_000;
    let mut date = event_in("series-1", 7);
    date["type"] = "occurrence".into();
    let single = event_z("single", "singleInstance", start, end);
    let mut mock = MockGraph::start(vec![
        round(vec![date.clone()], "first"),
        round(vec![date, single], "second"),
    ])
    .await;
    sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    assert_eq!(held(db).await.0, ["series-1"]);
    change(db, "UPDATE calendars SET sync_token = NULL").await;
    let synced = sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    assert_eq!(held(db).await.0, ["series-1", "single"]);
    assert!(synced.new_events.is_empty(), "nobody is told of old events");
    let requests = mock.finish().await;
    assert!(
        requests[1]
            .path
            .contains("calendarView/delta?startDateTime=")
    );
}

/// An event made here, which Outlook then moved by an hour, is moved here.
#[tokio::test]
async fn an_event_that_came_with_a_z_goes_back_at_its_time() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let (start, end) = (ms("2030-05-14T09:30:00Z"), ms("2030-05-14T10:30:00Z"));
    core.create_event(crate::models::CreateEventArgs {
        account_id: 1,
        calendar_id: Some(1),
        summary: "single".into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: start - 3_600_000,
        ends_at: end - 3_600_000,
        all_day: false,
        attendees: vec![],
        url: None,
    })
    .await
    .unwrap();
    let mut mock = MockGraph::start(vec![
        Response {
            status: 201,
            body: json!({ "id": "single" }),
        },
        round(
            vec![event_z("single", "singleInstance", start, end)],
            "first",
        ),
        Response::json(json!({ "id": "single" })),
    ])
    .await;
    push(db, &mock.token).await;
    sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    let event = db
        .read(|conn| Ok(repo::calendar::list_range(conn, 0, i64::MAX / 2)?.remove(0)))
        .await
        .unwrap();
    assert_eq!((event.starts_at, event.ends_at), (start, Some(end)));
    core.update_event(UpdateEventArgs {
        event_id: event.id,
        summary: event.summary.clone().unwrap(),
        description: event.description.clone(),
        location: event.location.clone(),
        join_url: event.join_url.clone(),
        starts_at: start + 3_600_000,
        ends_at: Some(end + 3_600_000),
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: None,
        series: false,
    })
    .await
    .unwrap();
    push(db, &mock.token).await;
    let requests = mock.finish().await;
    assert_eq!(requests[2].method, "PATCH");
    assert_eq!(requests[2].path, "/v1.0/me/events/single");
    let sent = &requests[2].body;
    assert_eq!(
        sent["start"],
        json!({ "dateTime": "2030-05-14T10:30:00", "timeZone": "UTC" })
    );
    assert_eq!(
        sent["end"],
        json!({ "dateTime": "2030-05-14T11:30:00", "timeZone": "UTC" })
    );
    assert!(sent.get("subject").is_none(), "only the times have changed");
}

/// Outlook names none of the events that were deleted while nobody asked.
#[tokio::test]
async fn events_that_a_whole_round_does_not_name_go() {
    // The first ends an old window, the second a delta link that expired.
    for expired in [false, true] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let names = ["edited", "gone", "answered", "mailed", "sent", "stays"];
        let mut before: Vec<_> = names.map(|name| event_in(name, 5)).into();
        before.push(event_in("older", -91));
        let occurrence = |id: &str, series: &str| {
            let mut occurrence = event_in(id, 6);
            occurrence["type"] = "occurrence".into();
            occurrence["seriesMasterId"] = series.into();
            occurrence
        };
        let old_round = if expired {
            Response {
                status: 410,
                body: json!({"error": {"code": "SyncStateNotFound"}}),
            }
        } else {
            round(vec![], "second")
        };
        let mut mock = MockGraph::start(vec![
            round(before, "first"),
            old_round,
            round(
                vec![event_in("stays", 5), occurrence("of-series", "series")],
                "third",
            ),
            // Outlook is asked for each series made here that it didn't name.
            Response {
                status: 404,
                body: json!({"error": {"code": "ErrorItemNotFound"}}),
            },
            Response::json(event_in("kept-series", -400)),
            Response {
                status: 500,
                body: json!({"error": {"code": "InternalServerError"}}),
            },
        ])
        .await;
        sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
            .await
            .unwrap();
        change(
            db,
            "UPDATE calendar_events SET dirty = 1 WHERE caldav_href = 'edited';
             UPDATE calendar_events SET message_id = 7 WHERE caldav_href = 'mailed';
             INSERT INTO pending_actions (account_id, kind, payload, created_at)
             SELECT 1, 'cal_reminders', json_object('eventId', id), 0
             FROM calendar_events WHERE caldav_href = 'answered';
             INSERT INTO calendar_events
                (account_id, calendar_id, ical_uid, caldav_href, starts_at, ends_at, rrule, is_local)
             SELECT 1, 1, href, href, starts_at - 400 * 86400000, starts_at - 400 * 86400000 + 60000,
                    'FREQ=DAILY', 1
             FROM (SELECT 'gone-series' href UNION ALL SELECT 'kept-series'
                   UNION ALL SELECT 'series' UNION ALL SELECT 'unsure-series'), calendar_events
             WHERE caldav_href = 'stays';",
        )
        .await;
        let sent = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT id FROM calendar_events WHERE caldav_href = 'sent'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        window_left(db, Some(100)).await;
        // One that went up just now, which the server's list may not have.
        let pushes = db
            .read(move |conn| {
                Ok([PendingPush {
                    row: repo::calendar::sync_row_for(conn, sent)?.unwrap(),
                    calendar: repo::caldav::get_calendar(conn, 1)?.unwrap(),
                    reminders: Vec::new(),
                    answers: Vec::new(),
                }])
            })
            .await
            .unwrap();
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &pushes)
            .await
            .unwrap()
            .renewed
            .unwrap();
        let asked = mock.finish().await;
        let asked: Vec<&str> = asked[3..]
            .iter()
            .map(|request| request.path.as_str())
            .collect();
        let series = ["gone-series", "kept-series", "unsure-series"];
        assert_eq!(asked, series.map(|id| format!("/v1.0/me/events/{id}")));
        let left = [
            "answered",
            "edited",
            "kept-series",
            "of-series",
            "older",
            "sent",
            "series",
            "stays",
            "unsure-series",
        ];
        assert_eq!(held(db).await, (left.map(str::to_owned).into(), Some(400)));
        let mailed = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT deleted, status FROM calendar_events WHERE message_id = 7",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(mailed, (1, "CANCELLED".to_owned()));
    }
}

/// Outlook also says "removed" of an event outside the window that only
/// changed, by its own id or that of its series.
#[tokio::test]
async fn an_event_outside_the_window_stays_when_outlook_calls_it_removed() {
    let ids = [
        "before", "inside", "ahead", "series", "ended", "running", "yearly",
    ];
    let removed: Vec<_> = ids
        .iter()
        .map(|id| json!({"id": id, "@removed": {"reason": "deleted"}}))
        .collect();
    // An account from before the window's end was noted can't tell.
    for known in [true, false] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let occurrence = |id: &str, days: i64| {
            let mut occurrence = event_in(id, days);
            occurrence["type"] = "occurrence".into();
            occurrence["seriesMasterId"] = "series".into();
            occurrence
        };
        let mut rounds = vec![
            round(
                vec![
                    event_in("before", -100),
                    event_in("inside", 5),
                    event_in("ahead", 500),
                    occurrence("series-before", -100),
                    occurrence("series-inside", 6),
                    occurrence("series-ahead", 500),
                ],
                "first",
            ),
            round(removed.clone(), "second"),
        ];
        if !known {
            // The new window follows at once.
            rounds.push(round(vec![], "third"));
        }
        let mut mock = MockGraph::start(rounds).await;
        sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
            .await
            .unwrap();
        // Series made here, which Outlook names by their own id.
        change(
            db,
            "INSERT INTO calendar_events
                (account_id, calendar_id, ical_uid, caldav_href, starts_at, ends_at, rrule, is_local)
             SELECT 1, 1, href, href, starts_at - days * 86400000,
                    starts_at - days * 86400000 + 60000, rule, 1
             FROM (SELECT 'ended' href, 200 days, 'FREQ=DAILY;COUNT=3' rule
                   UNION ALL SELECT 'running', 200, 'FREQ=DAILY'
                   UNION ALL SELECT 'yearly', -450, 'FREQ=YEARLY'), calendar_events
             WHERE caldav_href = 'inside';",
        )
        .await;
        if !known {
            window_left(db, None).await;
        }
        sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
            .await
            .unwrap();
        let left: Vec<String> = if known {
            [
                "ahead",
                "before",
                "ended",
                "series-ahead",
                "series-before",
                "yearly",
            ]
            .map(str::to_owned)
            .into()
        } else {
            Vec::new()
        };
        assert_eq!(held(db).await, (left, Some(400)));
        assert_eq!(mock.finish().await.len(), if known { 2 } else { 3 });
    }
}

/// What the old window brought counts when the new one doesn't begin, which
/// is tried again.
#[tokio::test]
async fn a_new_window_that_fails_keeps_what_the_old_one_brought() {
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let mut mock = MockGraph::start(vec![
        round(vec![event_in("soon", 7)], "first"),
        round(vec![event_in("new", 8)], "second"),
        Response {
            status: 429,
            body: json!({"error": {"code": "TooManyRequests"}}),
        },
        round(vec![], "third"),
        round(vec![event_in("new", 8)], "fourth"),
    ])
    .await;
    sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    window_left(db, Some(100)).await;
    let synced = sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    assert_eq!(synced.new_events.len(), 1);
    assert!(synced.calendar_error.is_some());
    assert!(matches!(
        synced.stopped,
        Some(CoreError::RateLimited { .. })
    ));
    assert_eq!(held(db).await.0, ["new", "soon"]);

    let synced = sync_connection(db, &EventBus::new(), &mock.token, 1, 1, &[])
        .await
        .unwrap();
    assert!(synced.stopped.is_none() && synced.calendar_error.is_none());
    assert_eq!(held(db).await, (vec!["new".into()], Some(400)));
    mock.finish().await;
}

/// Outlook says a calendar's color but takes none of ours, so one chosen
/// here stays on this device.
#[tokio::test]
async fn calendars_take_outlooks_names_and_colors_but_for_those_chosen_here() {
    let (_temp, core) = core().await;
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendars (id, account_id, connection_id, url, color)
                 VALUES (2, 1, 1, 'calendar-2', '#123456');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let colors = async || {
        let mut calendars = core.list_calendars(Some(1)).await.unwrap();
        calendars.sort_by_key(|calendar| calendar.id);
        calendars
            .into_iter()
            .map(|calendar| calendar.color.unwrap())
            .collect::<Vec<_>>()
    };
    // The one without a color gets one here.
    let unused = crate::calendar_colors::PALETTE[0];
    assert_eq!(colors().await, [unused, "#123456"]);
    let mut events = core.bus.subscribe();
    let chosen = core.set_calendar_color(2, "#D50000").await.unwrap();
    assert!(chosen.color_here);
    assert!(matches!(
        events.try_recv(),
        Ok(crate::events::CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    assert!(core.set_calendar_color(2, "red").await.is_err());
    assert_eq!(colors().await, [unused, "#d50000"]);

    let listed = |first: &str| {
        Response::json(json!({"value": [
            {"id": "calendar-1", "name": "Calendar", "hexColor": first},
            {"id": "calendar-2", "name": "Team", "hexColor": "#0078D4"},
            {"id": "not-here", "name": "New", "hexColor": "#0078D4"},
        ]}))
    };
    // A calendar whose color nobody chose has an empty one in Outlook.
    let mut mock = MockGraph::start(vec![listed(""), listed("#A6D1F5"), listed("#A6D1F5")]).await;
    for (changed, first) in [(true, unused), (true, "#a6d1f5"), (false, "#a6d1f5")] {
        let taken = take_names_and_colors(&core.calendar_db, &mock.token, 1, 1)
            .await
            .unwrap();
        assert_eq!(taken, changed);
        assert_eq!(colors().await, [first, "#d50000"]);
        // They have the names they have in Outlook, too.
        let calendars = core.list_calendars(Some(1)).await.unwrap();
        let mut names: Vec<_> = calendars
            .iter()
            .map(|calendar| calendar.display_name.clone().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["Calendar", "Team"]);
    }
    mock.finish().await;
    // It goes back to the color it has in Outlook now.
    let mut events = core.bus.subscribe();
    let dropped = core.drop_own_calendar_color(2).await.unwrap();
    assert_eq!(dropped.color.as_deref(), Some("#0078d4"));
    assert!(!dropped.color_here);
    assert!(matches!(
        events.try_recv(),
        Ok(crate::events::CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    assert_eq!(colors().await, ["#a6d1f5", "#0078d4"]);
    assert!(core.drop_own_calendar_color(99).await.is_err());
}

/// A color goes to the server first, so one that can't be reached or signed
/// in to changes nothing here.
#[tokio::test]
async fn a_color_the_server_never_heard_of_is_not_taken_here() {
    let (_temp, core) = core().await;
    core.calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url, username)
                 VALUES (2, 1, 'generic', 'https://dav.example.com/', 'me');
                 INSERT INTO calendars (id, account_id, connection_id, url, color)
                 VALUES (3, 1, 2, 'https://dav.example.com/home/work/', '#123456');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(core.set_calendar_color(3, "#d50000").await.is_err());
    let color = core
        .calendar_db
        .read(|conn| repo::caldav::get_calendar(conn, 3))
        .await
        .unwrap()
        .unwrap()
        .color;
    assert_eq!(color.as_deref(), Some("#123456"));
}

/// A date changed here of a series that is deleted in Outlook stays on this
/// device (#2059).
#[tokio::test]
async fn a_changed_date_of_a_series_deleted_in_outlook_is_kept() {
    let (_temp, core) = core().await;
    let master = local_series(&core.calendar_db).await;
    let start = core
        .calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET caldav_href = 'master', dirty = 0, edited_fields = 0
                 WHERE id = ?1",
                [master],
            )?;
            let link = "https://graph.microsoft.com/v1.0/delta/before";
            repo::caldav::set_sync_state(conn, 1, None, Some(link), 0)?;
            let start = repo::calendar::sync_row_for(conn, master)?
                .unwrap()
                .event
                .starts_at;
            let payload = serde_json::to_value(QueuedOccurrence {
                event_id: master,
                occurrence: start,
                change: Some(crate::caldav::task::OccurrenceChange {
                    summary: Some("Outside".into()),
                    ..Default::default()
                }),
                at: 1,
                schedule: false,
            })?;
            let kind = crate::caldav::task::OCCURRENCE_KIND;
            repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
            Ok(start)
        })
        .await
        .unwrap();
    let gone = json!({"id": "master", "@removed": {"reason": "deleted"}});
    let mock = MockGraph::start(vec![
        round(vec![gone], "after"),
        round(Vec::new(), "renewed"),
    ])
    .await;
    let mut told = core.bus.subscribe();
    super::sync_calendar(
        &core.calendar_db,
        &core.bus,
        &mock.token,
        1,
        1,
        "calendar-1",
        &[],
    )
    .await
    .unwrap();
    let mut deleted = Vec::new();
    while let Ok(event) = told.try_recv() {
        if let crate::events::CoreEvent::ChangedSeriesDeleted { event_id, .. } = event {
            deleted.push(event_id);
        }
    }
    assert_eq!(deleted, [master]);
    let events = core
        .calendar_db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT summary, starts_at FROM calendar_events")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(String, i64)>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(events, [("Outside (conflict copy)".to_owned(), start)]);
}

/// A weekly series made here at `start` on a device in `zone`, still to go up.
async fn series_in(db: &Db, zone: &str, start: i64) -> i64 {
    let (id, row) = db
        .write(move |conn| {
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(1),
                &format!("series-{start}@test"),
                "Weekly",
                None,
                None,
                None,
                None,
                "me@test.dev",
                &[],
                start,
                start + 3_600_000,
                false,
            )?;
            Ok((id, repo::calendar::sync_row_for(conn, id)?.unwrap()))
        })
        .await
        .unwrap();
    let raw = {
        let _device = crate::calendar::test_zone::set(zone);
        crate::calendar::editor::apply(
            &crate::caldav::push::build_put_body(&row, None),
            &row.ical_uid,
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=30".into()),
                ..Default::default()
            },
        )
        .unwrap()
    };
    db.write(move |conn| {
        conn.execute(
            "UPDATE calendar_events SET rrule = 'FREQ=WEEKLY;COUNT=30', ical_raw = ?2,
                 dirty = 1, edited_fields = ?3 WHERE id = ?1",
            rusqlite::params![id, raw, EditedFields::ALL.bits()],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    id
}

/// Sends what waits, as the account `owner`.
async fn push_as(db: &Db, owner: i64, token: &str) -> Result<()> {
    let pushes = pushes(db).await;
    assert_eq!(pushes.len(), 1);
    push_row(db, Owner::Account(owner), token, &pushes[0]).await
}

fn zones(body: &serde_json::Value) -> [&str; 3] {
    [
        body["start"]["timeZone"].as_str().unwrap(),
        body["end"]["timeZone"].as_str().unwrap(),
        body["recurrence"]["range"]["recurrenceTimeZone"]
            .as_str()
            .unwrap(),
    ]
}

#[tokio::test]
async fn a_single_event_goes_up_in_the_zones_it_was_given() {
    for (zone, expected) in [
        (
            "Europe/Madrid",
            ["Romance Standard Time", "Eastern Standard Time"],
        ),
        // One that Outlook has no name for goes up in UTC.
        ("Antarctica/Troll", ["UTC", "UTC"]),
    ] {
        let (_temp, core) = core().await;
        let start = ms("2027-03-01T10:00:00Z");
        core.calendar_db
            .write(move |conn| {
                let id = repo::calendar::insert_local(
                    conn,
                    1,
                    Some(1),
                    "flight@test",
                    "Flight",
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    start,
                    start + 8 * 3_600_000,
                    false,
                )?;
                let row = repo::calendar::sync_row_for(conn, id)?.unwrap();
                let zones = crate::calendar::event_zones::EventZones {
                    start: zone.into(),
                    end: "America/New_York".into(),
                };
                let raw = crate::calendar::event_zones::put_in(
                    &crate::caldav::push::build_put_body(&row, None),
                    &row.ical_uid,
                    &zones,
                )?;
                repo::calendar::set_series_copy(conn, id, &raw, None)?;
                conn.execute("UPDATE calendar_events SET dirty = 1 WHERE id = ?1", [id])?;
                Ok(())
            })
            .await
            .unwrap();
        let mut mock = MockGraph::start(vec![Response::json(json!({"id": "flight"}))]).await;
        push_as(&core.calendar_db, 1, &mock.token).await.unwrap();
        let body = mock.finish().await.remove(0).body;
        let named = ["start", "end"].map(|time| body[time]["timeZone"].as_str().unwrap());
        assert_eq!(named, expected, "{zone}");
    }
}

fn zone_refused() -> Response {
    Response {
        status: 400,
        body: json!({"error": {
            "code": "TimeZoneNotSupportedException",
            "message": "A valid TimeZone value must be specified.",
        }}),
    }
}

/// The occurrence of `created-master` at `start`, as Outlook gives it.
fn occurrence_there(id: &str, start: &str) -> serde_json::Value {
    let mut there = event(id, start);
    there["type"] = "occurrence".into();
    there["seriesMasterId"] = "created-master".into();
    there["originalStart"] = format!("{start}Z").into();
    let end = ms(&format!("{start}Z")) + 3_600_000;
    there["end"]["dateTime"] = chrono::DateTime::from_timestamp_millis(end)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
        .into();
    there
}

fn listed_there(events: Vec<serde_json::Value>) -> Response {
    Response::json(json!({
        "value": events,
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta/series",
    }))
}

async fn starts(core: &crate::Core, series: i64) -> Vec<i64> {
    let mut starts: Vec<_> = core
        .list_events(ms("2027-01-01T00:00:00Z"), ms("2027-08-01T00:00:00Z"))
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.id == series)
        .map(|event| event.starts_at)
        .collect();
    starts.sort_unstable();
    starts
}

/// The edit of the whole series from its occurrence at `occurrence`.
fn whole_series(series: i64, occurrence: i64, summary: &str, starts_at: i64) -> UpdateEventArgs {
    UpdateEventArgs {
        event_id: series,
        summary: summary.into(),
        description: None,
        location: None,
        join_url: None,
        starts_at,
        ends_at: Some(starts_at + 3_600_000),
        all_day: false,
        attendees: vec![],
        notify: false,
        occurrence: Some(occurrence),
        series: true,
    }
}

#[tokio::test]
async fn a_series_goes_up_at_its_time_in_the_zone_of_its_city() {
    for (zone, windows, winter, summer) in [
        (
            "America/Vancouver",
            "British Columbia Standard Time",
            17,
            17,
        ),
        ("America/Edmonton", "Alberta Standard Time", 16, 16),
        ("America/Inuvik", "Alberta Standard Time", 16, 16),
        ("America/Winnipeg", "Manitoba Standard Time", 15, 15),
        ("America/Los_Angeles", "Pacific Standard Time", 18, 17),
        ("America/Denver", "Mountain Standard Time", 17, 16),
        ("America/Chicago", "Central Standard Time", 16, 15),
    ] {
        for (day, hour) in [("2027-01-05", winter), ("2027-07-06", summer)] {
            let (_temp, core) = core().await;
            let start = ms(&format!("{day}T{hour}:00:00Z"));
            series_in(&core.calendar_db, zone, start).await;
            let mut mock =
                MockGraph::start(vec![Response::json(json!({"id": "created-master"}))]).await;
            push_as(&core.calendar_db, 1, &mock.token).await.unwrap();
            let requests = mock.finish().await;
            let body = &requests[0].body;
            assert_eq!(zones(body), [windows; 3], "{zone}");
            assert_eq!(
                body["start"]["dateTime"],
                format!("{day}T10:00:00"),
                "{zone}"
            );
            assert_eq!(body["end"]["dateTime"], format!("{day}T11:00:00"), "{zone}");
            assert_eq!(body["recurrence"]["range"]["startDate"], day, "{zone}");
        }
    }
}

#[tokio::test]
async fn a_server_without_the_new_zones_gets_older_ones_on_the_same_clock() {
    for (owner, zone, new, older, hour) in [
        (
            901,
            "America/Vancouver",
            "British Columbia Standard Time",
            "Yukon Standard Time",
            17,
        ),
        (
            902,
            "America/Edmonton",
            "Alberta Standard Time",
            "Canada Central Standard Time",
            16,
        ),
        (
            903,
            "America/Winnipeg",
            "Manitoba Standard Time",
            "SA Pacific Standard Time",
            15,
        ),
    ] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let winter = ms(&format!("2027-01-05T{hour}:00:00Z"));
        let summer = ms(&format!("2027-07-06T{hour}:00:00Z"));
        let series = series_in(db, zone, winter).await;
        let instances = [("winter", "2027-01-05"), ("summer", "2027-07-06")]
            .map(|(id, day)| occurrence_there(id, &format!("{day}T{hour}:00:00")));
        let mut mock = MockGraph::start(vec![
            zone_refused(),
            Response::json(json!({"id": "created-master"})),
            listed_there(instances.to_vec()),
            Response::json(json!({"id": "second-master"})),
        ])
        .await;
        push_as(db, owner, &mock.token).await.unwrap();
        // What comes back is the series as it is here, with nothing to send.
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
            .await
            .unwrap();
        assert_eq!(starts(&core, series).await, [winter, summer], "{zone}");
        let waiting = db
            .read(|conn| crate::caldav::route::pending(conn, 1, &[], &Default::default()))
            .await
            .unwrap();
        assert!(waiting.pushes.is_empty(), "{zone}");
        // The next one asks no more.
        series_in(db, zone, summer).await;
        push_as(db, owner, &mock.token).await.unwrap();

        let requests = mock.finish().await;
        assert_eq!(zones(&requests[0].body), [new; 3]);
        assert_eq!(zones(&requests[1].body), [older; 3]);
        assert_eq!(zones(&requests[3].body), [older; 3]);
        assert_eq!(requests[1].body["start"]["dateTime"], "2027-01-05T10:00:00");
        assert_eq!(requests[3].body["start"]["dateTime"], "2027-07-06T10:00:00");
        // Nothing but the zone differs, so the event is made once.
        let mut first = requests[0].body.clone();
        first["start"]["timeZone"] = older.into();
        first["end"]["timeZone"] = older.into();
        first["recurrence"]["range"]["recurrenceTimeZone"] = older.into();
        assert!(first["transactionId"].is_string(), "{zone}");
        assert_eq!(first, requests[1].body, "{zone}");
    }
}

#[tokio::test]
async fn an_event_refused_in_both_zones_tells_of_its_own() {
    let refused = |message: &str| Response {
        status: 400,
        body: json!({"error": {"code": "TimeZoneNotSupportedException", "message": message}}),
    };
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    series_in(db, "America/Vancouver", ms("2027-01-05T17:00:00Z")).await;
    let mut mock = MockGraph::start(vec![
        refused("the event's own"),
        refused("the older one"),
        Response::json(json!({"id": "created-master"})),
    ])
    .await;
    let error = push_as(db, 914, &mock.token).await.unwrap_err();
    assert!(error.to_string().contains("the event's own"), "{error}");
    // Nothing is learned from that, so the next time starts anew.
    push_as(db, 914, &mock.token).await.unwrap();
    let requests = mock.finish().await;
    let names = ["British Columbia Standard Time", "Yukon Standard Time"];
    assert_eq!(zones(&requests[0].body), [names[0]; 3]);
    assert_eq!(zones(&requests[1].body), [names[1]; 3]);
    assert_eq!(zones(&requests[2].body), [names[0]; 3]);
}

#[tokio::test]
async fn only_a_refused_new_zone_has_an_event_sent_again() {
    let other = |status, code: &str| Response {
        status,
        body: json!({"error": {"code": code, "message": "The time zone is not supported."}}),
    };
    for (owner, zone, answer) in [
        (
            911,
            "America/Vancouver",
            other(400, "ErrorPropertyValidationFailure"),
        ),
        (
            912,
            "America/Vancouver",
            other(500, "TimeZoneNotSupportedException"),
        ),
        (913, "America/Los_Angeles", zone_refused()),
    ] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let series = series_in(db, zone, ms("2027-01-05T18:00:00Z")).await;
        // The mock takes one request only.
        let mut mock = MockGraph::start(vec![answer]).await;
        let error = push_as(db, owner, &mock.token).await.unwrap_err();
        assert!(matches!(error, CoreError::Network(_)), "{error}");
        // The server's own answer, not that nobody took a second request.
        assert!(error.to_string().contains("request failed ("), "{error}");
        assert_eq!(mock.finish().await.len(), 1);
        let row = db
            .read(move |conn| repo::calendar::sync_row_for(conn, series))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.caldav_href, None, "it waits to go up");
    }
}

fn patched() -> Response {
    Response::json(json!({"id": "created-master"}))
}

/// The answer to which time zone Outlook has the series in.
fn repeats_in(zone: &str) -> Response {
    Response::json(json!({"recurrence": {"range": {"recurrenceTimeZone": zone}}}))
}

/// The weekly series made at 10:00 on 5 January 2027 in `zone` that Outlook
/// shows an hour later in winter, and how `rest` of the requests are answered.
async fn late_series(
    zone: &str,
    start: i64,
    rest: Vec<Response>,
) -> (tempfile::TempDir, crate::Core, i64, MockGraph) {
    let (temp, core) = core().await;
    let db = &core.calendar_db;
    let series = series_in(db, zone, start).await;
    let there = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string()
    };
    // Both have the same clock in summer.
    let summer = start + 26 * 7 * DAY_MS;
    let summer = if zone == "America/Los_Angeles" {
        summer - HOUR_MS
    } else {
        summer
    };
    let mut answers = vec![
        patched(),
        listed_there(vec![
            occurrence_there("winter", &there(start + HOUR_MS)),
            occurrence_there("summer", &there(summer)),
        ]),
    ];
    answers.extend(rest);
    let mock = MockGraph::start(answers).await;
    push_as(db, 1, &mock.token).await.unwrap();
    sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    assert_eq!(starts(&core, series).await, [start + HOUR_MS, summer]);
    (temp, core, series, mock)
}

const HOUR_MS: i64 = 3_600_000;
const OLD_ZONE: &str = "Pacific Standard Time";
const NEW_ZONE: &str = "British Columbia Standard Time";

fn times(body: &serde_json::Value) -> [&str; 2] {
    ["start", "end"].map(|at| body[at]["dateTime"].as_str().unwrap())
}

#[tokio::test]
async fn a_series_outlook_has_an_hour_late_can_be_put_right() {
    let start = ms("2027-01-05T17:00:00Z");
    let rest = vec![patched(), repeats_in(OLD_ZONE), patched()];
    let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
    let db = &core.calendar_db;
    // Its title alone leaves the time as Outlook has it.
    let shown = start + HOUR_MS;
    core.update_event(whole_series(series, shown, "Renamed", shown))
        .await
        .unwrap();
    push_as(db, 1, &mock.token).await.unwrap();
    core.update_event(whole_series(series, shown, "Renamed", start))
        .await
        .unwrap();
    push_as(db, 1, &mock.token).await.unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests[2].body, json!({"subject": "Renamed"}));
    assert_eq!(requests[3].method, "GET");
    assert!(requests[3].path.contains("created-master"));
    let moved = &requests[4].body;
    assert_eq!(times(moved), ["2027-01-05T10:00:00", "2027-01-05T11:00:00"]);
    assert_eq!(zones(moved), [NEW_ZONE; 3]);
}

/// In summer it shows its own time, and moves from that.
#[tokio::test]
async fn a_late_series_moves_from_its_time_in_summer() {
    let start = ms("2027-01-05T17:00:00Z");
    let rest = vec![repeats_in(OLD_ZONE), patched()];
    let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
    let summer = ms("2027-07-06T17:00:00Z");
    core.update_event(whole_series(series, summer, "Weekly", summer - HOUR_MS))
        .await
        .unwrap();
    push_as(&core.calendar_db, 1, &mock.token).await.unwrap();
    let moved = &mock.finish().await[3].body;
    assert_eq!(times(moved), ["2027-01-05T09:00:00", "2027-01-05T10:00:00"]);
    assert_eq!(zones(moved), [NEW_ZONE; 3]);
}

#[tokio::test]
async fn a_late_series_keeps_the_time_shown_when_its_end_or_rule_changes() {
    let start = ms("2027-01-05T17:00:00Z");
    let shown = start + HOUR_MS;
    for rule in [None, Some("FREQ=WEEKLY;INTERVAL=2;COUNT=30")] {
        let rest = vec![repeats_in(OLD_ZONE), patched()];
        let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
        let mut edit = whole_series(series, shown, "Weekly", shown);
        if rule.is_none() {
            edit.ends_at = Some(shown + HOUR_MS + HOUR_MS / 2);
        }
        let patch = EventEditorPatch {
            rrule: rule.map(str::to_owned),
            ..Default::default()
        };
        core.update_event_with_details(edit, patch).await.unwrap();
        push_as(&core.calendar_db, 1, &mock.token).await.unwrap();
        let sent = &mock.finish().await[3].body;
        let end = match rule {
            None => "2027-01-05T12:30:00",
            Some(_) => "2027-01-05T12:00:00",
        };
        assert_eq!(times(sent), ["2027-01-05T11:00:00", end], "{rule:?}");
        assert_eq!(zones(sent), [NEW_ZONE; 3], "{rule:?}");
    }
}

/// Only the zones new in Windows are taken for late. Any other series moves
/// as far as its occurrence did, and Outlook isn't asked for its zone.
#[tokio::test]
async fn a_series_in_another_zone_moves_as_far_as_its_occurrence() {
    let start = ms("2027-01-05T18:00:00Z");
    let (_temp, core, series, mut mock) =
        late_series("America/Los_Angeles", start, vec![patched()]).await;
    core.update_event(whole_series(series, start + HOUR_MS, "Weekly", start))
        .await
        .unwrap();
    push_as(&core.calendar_db, 1, &mock.token).await.unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests[2].method, "PATCH");
    let moved = &requests[2].body;
    assert_eq!(times(moved), ["2027-01-05T09:00:00", "2027-01-05T10:00:00"]);
    assert_eq!(moved["start"]["timeZone"], OLD_ZONE);
    assert_eq!(moved["end"]["timeZone"], OLD_ZONE);
    assert!(moved.get("recurrence").is_none(), "{moved}");
}

#[tokio::test]
async fn the_pattern_goes_up_only_with_a_change_of_zone() {
    let start = ms("2027-01-05T17:00:00Z");
    let none = || Response::json(json!({"recurrence": null}));
    for (there, zone, with_pattern) in [
        (repeats_in(NEW_ZONE), NEW_ZONE, false),
        (
            repeats_in("Yukon Standard Time"),
            "Yukon Standard Time",
            false,
        ),
        (repeats_in(OLD_ZONE), NEW_ZONE, true),
        (repeats_in("tzone://Microsoft/Custom"), NEW_ZONE, true),
        (none(), NEW_ZONE, true),
    ] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let series = series_in(db, "America/Vancouver", start).await;
        let mut mock = MockGraph::start(vec![patched(), there, patched()]).await;
        push_as(db, 1, &mock.token).await.unwrap();
        core.update_event(whole_series(series, start, "Weekly", start + HOUR_MS))
            .await
            .unwrap();
        push_as(db, 1, &mock.token).await.unwrap();
        let requests = mock.finish().await;
        assert_eq!(requests[1].method, "GET");
        let moved = &requests[2].body;
        assert_eq!(times(moved), ["2027-01-05T11:00:00", "2027-01-05T12:00:00"]);
        assert_eq!(moved["start"]["timeZone"], zone);
        assert_eq!(moved["end"]["timeZone"], zone);
        assert_eq!(moved.get("recurrence").is_some(), with_pattern, "{moved}");
    }
}

#[tokio::test]
async fn a_move_waits_while_outlook_does_not_say_its_zone() {
    let start = ms("2027-01-05T17:00:00Z");
    let (_temp, core) = core().await;
    let db = &core.calendar_db;
    let series = series_in(db, "America/Vancouver", start).await;
    let failed = Response {
        status: 500,
        body: json!({"error": {"code": "internalServerError", "message": "Try again."}}),
    };
    let answers = vec![patched(), failed, repeats_in(NEW_ZONE), patched()];
    let mut mock = MockGraph::start(answers).await;
    push_as(db, 1, &mock.token).await.unwrap();
    core.update_event(whole_series(series, start, "Weekly", start + HOUR_MS))
        .await
        .unwrap();
    push_as(db, 1, &mock.token).await.unwrap_err();
    // It is still there to send.
    push_as(db, 1, &mock.token).await.unwrap();
    let requests = mock.finish().await;
    assert_eq!(times(&requests[3].body)[0], "2027-01-05T11:00:00");
}

#[tokio::test]
async fn a_change_still_waiting_follows_a_late_series() {
    let start = ms("2027-01-05T17:00:00Z");
    let shown = start + HOUR_MS;
    let next = ms("2027-01-12T18:00:00Z");
    // Put right, and with a new end at the time it shows.
    for (starts_at, hours, named) in [(start, 1, next - HOUR_MS), (shown, 2, next)] {
        let rest = vec![listed_there(vec![occurrence_there(
            "next",
            "2027-01-12T18:00:00",
        )])];
        let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
        let db = &core.calendar_db;
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
            .await
            .unwrap();
        mock.finish().await;
        let mut own = whole_series(series, next, "Only this one", next);
        own.series = false;
        core.update_event(own).await.unwrap();
        let mut edit = whole_series(series, shown, "Weekly", starts_at);
        edit.ends_at = Some(starts_at + hours * HOUR_MS);
        core.update_event(edit).await.unwrap();
        let waiting: Vec<QueuedOccurrence> = pending_occurrence_actions(db)
            .await
            .into_iter()
            .map(|action| serde_json::from_value(action.payload).unwrap())
            .collect();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].occurrence, named);
    }
}

#[tokio::test]
async fn a_waiting_deletion_follows_a_new_pattern() {
    let start = ms("2027-01-05T17:00:00Z");
    let next = ms("2027-01-12T18:00:00Z");
    let summer = ms("2027-07-06T17:00:00Z");
    let there = occurrence_there("next", "2027-01-12T18:00:00");
    let rest = vec![listed_there(vec![there])];
    let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
    let db = &core.calendar_db;
    sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
        .await
        .unwrap();
    mock.finish().await;
    core.delete_occurrence(series, next).await.unwrap();
    // From a date in summer, which shows the series' own time.
    let patch = EventEditorPatch {
        rrule: Some("FREQ=WEEKLY;COUNT=40".into()),
        ..Default::default()
    };
    core.update_event_with_details(whole_series(series, summer, "Weekly", summer), patch)
        .await
        .unwrap();
    let waiting = pending_occurrence_actions(db).await;
    assert_eq!(waiting.len(), 1);
    let queued: QueuedOccurrence = serde_json::from_value(waiting[0].payload.clone()).unwrap();
    assert_eq!(queued.occurrence, next - HOUR_MS);
    assert!(queued.change.is_none());
}

/// The dates the own copy of `series` has changed on their own, and those it
/// leaves out, each by its name.
async fn own_dates(db: &Db, series: i64) -> (Vec<i64>, Vec<i64>) {
    let row = db
        .read(move |conn| repo::calendar::sync_row_for(conn, series))
        .await
        .unwrap()
        .unwrap();
    let raw = row.ical_raw.unwrap();
    let changed = crate::calendar::parse_ics(&raw)
        .into_iter()
        .filter_map(|event| event.recurrence_id_ms)
        .collect();
    (changed, crate::calendar::repetition(&raw).1)
}

/// Outlook forgets the dates changed on their own along with the old zone,
/// and what it lists then is what shows. One it kept has its new name.
#[tokio::test]
async fn a_late_series_with_a_changed_and_a_deleted_date_can_be_put_right() {
    let start = ms("2027-01-05T17:00:00Z");
    let shown = start + HOUR_MS;
    let moved_to = ms("2027-01-12T21:00:00Z");
    let deleted = ms("2027-01-19T18:00:00Z");
    let summer = ms("2027-07-06T17:00:00Z");
    let week = 7 * DAY_MS;
    let exception = |original: &str| {
        let mut changed = occurrence_there("changed", "2027-01-12T21:00:00");
        changed["type"] = "exception".into();
        changed["originalStart"] = original.into();
        changed
    };
    for kept in [false, true] {
        let changed = if kept {
            exception("2027-01-12T17:00:00Z")
        } else {
            occurrence_there("changed", "2027-01-12T17:00:00")
        };
        let rest = vec![
            listed_there(vec![
                exception("2027-01-12T18:00:00Z"),
                occurrence_there("deleted", "2027-01-19T18:00:00"),
            ]),
            Response {
                status: 204,
                body: json!(null),
            },
            repeats_in(OLD_ZONE),
            patched(),
            listed_there(vec![
                occurrence_there("winter", "2027-01-05T17:00:00"),
                changed,
                occurrence_there("deleted", "2027-01-19T17:00:00"),
                occurrence_there("summer", "2027-07-06T17:00:00"),
            ]),
        ];
        let (_temp, core, series, mut mock) = late_series("America/Vancouver", start, rest).await;
        let db = &core.calendar_db;
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
            .await
            .unwrap();
        core.delete_occurrence(series, deleted).await.unwrap();
        let queued = pending_occurrence_actions(db).await.remove(0);
        let change: QueuedOccurrence = serde_json::from_value(queued.payload.clone()).unwrap();
        let row = db
            .read(move |conn| repo::calendar::sync_row_for(conn, series))
            .await
            .unwrap()
            .unwrap();
        assert!(
            change_occurrence(db, &mock.token, 1, &row, &change)
                .await
                .unwrap()
        );
        db.write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET state = 'cancelled' WHERE id = ?1",
                [queued.id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            own_dates(db, series).await,
            (vec![ms("2027-01-12T18:00:00Z")], vec![deleted])
        );

        core.update_event(whole_series(series, shown, "Weekly", start))
            .await
            .unwrap();
        // By the time they have in the series from now on.
        assert_eq!(
            own_dates(db, series).await,
            (vec![start + week], vec![start + 2 * week])
        );
        push_as(db, 1, &mock.token).await.unwrap();
        sync_calendar(db, &mock.token, 1, 1, "calendar-1", &[])
            .await
            .unwrap();
        let second = if kept { moved_to } else { start + week };
        assert_eq!(
            starts(&core, series).await,
            [start, second, start + 2 * week, summer]
        );
        let names = if kept { vec![start + week] } else { vec![] };
        assert_eq!(own_dates(db, series).await, (names, vec![]));
        let details = core.event_editor_details(series, None).await.unwrap();
        assert_eq!(details.has_overrides, kept);
        let requests = mock.finish().await;
        assert_eq!(times(&requests[5].body)[0], "2027-01-05T10:00:00");
        assert_eq!(zones(&requests[5].body), [NEW_ZONE; 3]);
    }
}

/// Another program can leave dates in a copy that belong to none of the
/// series. On any server but Outlook's they stay as they are.
#[tokio::test]
async fn a_date_outside_its_series_stays_on_other_servers() {
    let start = ms("2027-01-05T17:00:00Z");
    let changed = "BEGIN:VEVENT\r\nUID:{uid}\r\n\
        RECURRENCE-ID;TZID=America/Vancouver:20270112T140000\r\n\
        DTSTART;TZID=America/Vancouver:20270112T140000\r\n\
        DTEND;TZID=America/Vancouver:20270112T143000\r\n\
        SUMMARY:Left behind\r\nEND:VEVENT\r\n";
    let rule = || Some("FREQ=WEEKLY;COUNT=40".to_owned());
    let left = ms("2027-01-12T21:00:00Z");
    for (changed, opened, rrule, taken) in [
        (changed, start, None, true),
        // Opened before the series went elsewhere, and saved for all of it.
        (changed, left, None, true),
        // Such a date locks the pattern.
        (changed, start, rule(), false),
        ("", start, rule(), true),
    ] {
        let (_temp, core) = core().await;
        let db = &core.calendar_db;
        let series = series_in(db, "America/Vancouver", start).await;
        db.write(move |conn| {
            let row = repo::calendar::sync_row_for(conn, series)?.unwrap();
            let raw = row
                .ical_raw
                .unwrap()
                .replacen(
                    "END:VEVENT",
                    "EXDATE;TZID=America/Vancouver:20270119T140000\r\nEND:VEVENT",
                    1,
                )
                .replace(
                    "END:VCALENDAR",
                    &format!("{}END:VCALENDAR", changed.replace("{uid}", &row.ical_uid)),
                );
            conn.execute_batch(
                "UPDATE calendar_connections SET kind = 'generic', base_url = 'https://dav.test/'",
            )?;
            conn.execute(
                "UPDATE calendar_events SET ical_raw = ?2, dirty = 0, edited_fields = 0,
                     caldav_href = 'https://dav.test/cal/one.ics' WHERE id = ?1",
                rusqlite::params![series, raw],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let own = async || {
            let row = db
                .read(move |conn| repo::calendar::sync_row_for(conn, series))
                .await
                .unwrap()
                .unwrap();
            let raw = row.ical_raw.unwrap();
            let left = raw.find("RECURRENCE-ID").map(|at| raw[at..].to_owned());
            let lines: Vec<String> = left
                .iter()
                .flat_map(|left| left.lines())
                .filter(|line| {
                    ["RECURRENCE-ID", "DTSTART", "DTEND", "SUMMARY"]
                        .iter()
                        .any(|name| line.starts_with(name))
                })
                .chain(raw.lines().filter(|line| line.starts_with("EXDATE")))
                .map(str::to_owned)
                .collect();
            (lines, row.event.starts_at)
        };
        let (mut lines, _) = own().await;
        assert_eq!(lines.len(), if changed.is_empty() { 1 } else { 5 });
        let summary = if opened == left {
            // Its own end is the one that was saved.
            for line in &mut lines {
                *line = line.replace("20270112T143000", "20270112T160000");
            }
            "Left behind"
        } else {
            "Weekly"
        };
        let mut edit = whole_series(series, opened, summary, opened);
        if rrule.is_none() {
            edit.ends_at = Some(opened + 2 * HOUR_MS);
        }
        let patch = EventEditorPatch {
            rrule,
            ..Default::default()
        };
        let edited = core.update_event_with_details(edit, patch).await;
        assert_eq!(edited.is_ok(), taken, "{edited:?}");
        assert_eq!(own().await, (lines, start));
    }
}
