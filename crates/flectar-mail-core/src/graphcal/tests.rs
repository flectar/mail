use super::*;
use crate::accounts::credentials::{CredentialStore, Slot};
use crate::caldav::task::QueuedOccurrence;
use crate::calendar::editor::EventEditorPatch;
use crate::graph::test_server::{MockGraph, Response};
use crate::models::UpdateEventArgs;
use serde_json::json;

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
async fn oversized_editor_metadata_does_not_block_delta_progress() {
    let (_temp, core) = core().await;
    let html = format!("<p>{}</p>", "long notes ".repeat(30_000));
    assert!(html.len() > 256 * 1024);
    let categories = (0..40).map(|i| format!("Category {i}")).collect::<Vec<_>>();
    let mut large = event("large", "2026-12-07T09:00:00");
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
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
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
    let (_, fresh) = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
        .await
        .unwrap();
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
                None,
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
    let error = sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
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
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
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
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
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
    sync_calendar(&core.calendar_db, &mock.token, 1, 1, "calendar-1")
        .await
        .unwrap();
    core.calendar_db
        .read(move |conn| {
            let event = repo::calendar::list_range(conn, 0, i64::MAX / 2)?.remove(0);
            assert_eq!(event.join_url.as_deref(), Some(link));
            assert!(!event.description.as_deref().unwrap().contains("https://"));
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
