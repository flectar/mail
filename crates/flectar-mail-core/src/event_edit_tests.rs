use crate::caldav::{DavResponse, Transport};
use crate::config::Paths;
use crate::db::repo;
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
        .read(|conn| crate::caldav::route::pending(conn, 1, &[]))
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
