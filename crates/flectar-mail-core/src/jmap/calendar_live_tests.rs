//! Calendars against a real Stalwart or Cyrus. Opt-in, as the contacts' tests
//! in `sync_tests`: each test needs a disposable account of one on loopback,
//! named by FLECTAR_CONTACTS_TEST_URL, FLECTAR_CONTACTS_TEST_USER and
//! FLECTAR_CONTACTS_TEST_PASSWORD (see `real_server`), and never runs in CI.

use super::*;
use crate::jmap::calendars::{self, Listing, Place};

/// What a call of the calendars of `c` answers, which must not fail.
async fn on_calendars(c: &ConnectedClient, method: &str, arguments: Value) -> Value {
    let using = [
        "urn:ietf:params:jmap:core",
        "urn:ietf:params:jmap:calendars",
    ];
    match c
        .calls(&using, vec![(method, arguments)])
        .await
        .unwrap()
        .pop()
    {
        Some(client::Answer::Done(answer)) => answer,
        other => panic!("{method}: {other:?}"),
    }
}

/// The address the server schedules the account of `c` by: its first
/// participant identity's, or the login of a server that lists none, such as
/// one that schedules nothing.
async fn calendar_address(c: &ConnectedClient) -> String {
    let account = calendars::remote_account(c).unwrap();
    let identities = on_calendars(
        c,
        "ParticipantIdentity/get",
        json!({"accountId": account, "ids": null}),
    )
    .await;
    eprintln!("identities: {identities:#}");
    let address = identities["list"][0]["calendarAddress"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| c.client.session().username().to_owned());
    address.trim_start_matches("mailto:").to_ascii_lowercase()
}

/// The event `remote` of the account of `c`, or None once it's gone.
async fn event_there(c: &ConnectedClient, remote: &str) -> Option<Value> {
    let account = calendars::remote_account(c).unwrap();
    let mut answer = on_calendars(
        c,
        "CalendarEvent/get",
        json!({"accountId": account, "ids": [remote]}),
    )
    .await;
    answer["list"].as_array_mut().unwrap().pop()
}

/// Takes every event the user may remove out of the account of `c`, so that
/// a test finds only its own, whatever ran there before. Those of calendars
/// the user may not write in stay, such as a server's calendar of birthdays.
/// The tests share the account, so they run one at a time.
async fn clear_events(c: &ConnectedClient) {
    let account = calendars::remote_account(c).unwrap();
    let listed = on_calendars(
        c,
        "Calendar/get",
        json!({"accountId": account, "ids": null, "properties": ["myRights"]}),
    )
    .await;
    let writable = listed["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|calendar| calendar["myRights"]["mayWriteAll"] == true)
        .filter_map(|calendar| calendar["id"].as_str())
        .collect::<HashSet<_>>();
    let found = on_calendars(c, "CalendarEvent/query", json!({"accountId": account})).await;
    let events = on_calendars(
        c,
        "CalendarEvent/get",
        json!({"accountId": account, "ids": found["ids"], "properties": ["calendarIds"]}),
    )
    .await;
    let removable = events["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| {
            event["calendarIds"]
                .as_object()
                .is_some_and(|ids| ids.keys().all(|id| writable.contains(id.as_str())))
        })
        .map(|event| event["id"].clone())
        .collect::<Vec<_>>();
    if !removable.is_empty() {
        let cleared = on_calendars(
            c,
            "CalendarEvent/set",
            json!({"accountId": account, "sendSchedulingMessages": false, "destroy": removable}),
        )
        .await;
        let refused = cleared["notDestroyed"].as_object();
        assert!(
            refused.is_none_or(|refused| refused.is_empty()),
            "{cleared:#}"
        );
    }
}

fn live_event(uid: &str, calendars: &[&str], title: &str) -> Value {
    json!({
        "@type": "Event", "version": "2.0", "uid": uid, "title": title,
        "calendarIds": calendars
            .iter()
            .map(|calendar| ((*calendar).to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>(),
        "start": "2027-04-01T10:00:00", "timeZone": "Europe/Madrid", "duration": "PT1H"
    })
}

mod server_changes {
    use super::*;

    /// The calendars and events of a real server come here without this app
    /// writing anything there, as with an account the user may only read.
    /// Runs against any account, as it changes nothing.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_calendars_come_here_without_writes() {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        let states = || async {
            let calendars =
                on_calendars(&c, "Calendar/get", json!({"accountId": account, "ids": []})).await;
            let events = on_calendars(
                &c,
                "CalendarEvent/get",
                json!({"accountId": account, "ids": []}),
            )
            .await;
            (calendars["state"].clone(), events["state"].clone())
        };
        let before = states().await;
        let (_dir, ctx, _config) = fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        assert_eq!(known, Some(Some(account.clone())));
        let connection = jmap_connection(&ctx).await.unwrap().id;
        let me = calendar_address(&c).await;
        let place = Place::of(&c).unwrap();
        let synced = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &[], &me)
            .await
            .unwrap();
        assert_eq!(synced.calendar_error, None);

        // Each subscribed calendar is here, read-only where the user may
        // write no event in it.
        let listed = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        eprintln!("calendars: {listed:#}");
        let mut expected = listed["list"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|calendar| calendar["isSubscribed"] != false)
            .map(|calendar| {
                let rights = &calendar["myRights"];
                let writes = rights["mayWriteAll"] == true || rights["mayWriteOwn"] == true;
                (calendar["name"].as_str().unwrap().to_owned(), !writes)
            })
            .collect::<Vec<_>>();
        expected.sort();
        let here = ctx
            .calendar_db
            .read(|conn| {
                let calendars = repo::caldav::list_calendars(conn, Some(1))?;
                Ok(calendars
                    .into_iter()
                    .map(|calendar| {
                        (
                            calendar.display_name.unwrap_or_default(),
                            calendar.read_only,
                        )
                    })
                    .collect::<Vec<_>>())
            })
            .await
            .unwrap();
        let mut here = here;
        here.sort();
        assert_eq!(here, expected);

        // Every event of theirs is here, and the server's state didn't move.
        let found = on_calendars(&c, "CalendarEvent/query", json!({"accountId": account})).await;
        let events = on_calendars(
            &c,
            "CalendarEvent/get",
            json!({"accountId": account, "ids": found["ids"], "properties": ["title"]}),
        )
        .await;
        let shown = shown_events(&ctx).await;
        for event in events["list"].as_array().unwrap() {
            let title = event["title"].as_str().unwrap_or_default();
            assert!(
                shown.iter().any(|(here, _)| here == title),
                "{title} not here: {shown:?}"
            );
        }
        assert_eq!(states().await, before, "the sync wrote to the server");
    }

    /// Calendars and their events come here from a real Stalwart or Cyrus,
    /// and follow as they change there.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_calendars_and_events_come_here() {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let (_dir, ctx, _config) = fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        assert_eq!(known, Some(Some(account.clone())));
        let connection = jmap_connection(&ctx).await.unwrap().id;
        let me = calendar_address(&c).await;
        let place = Place::of(&c).unwrap();
        let sync = || calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &[], &me);

        let listed = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        eprintln!("calendars: {listed:#}");
        let first = &listed["list"][0];
        let home = listed["list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|calendar| calendar["isDefault"] == true)
            .unwrap_or(first)["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let home_name = listed["list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|calendar| calendar["id"] == home.as_str())
            .unwrap()["name"]
            .as_str()
            .unwrap()
            .to_owned();
        let alert = |offset: &str| json!({"d1": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": offset}}});
        let made = on_calendars(
            &c,
            "Calendar/set",
            json!({
                "accountId": account,
                "create": {"second": {"name": "Second", "color": "red", "sortOrder": 50}},
                "update": {home.clone(): {"defaultAlertsWithTime": alert("-PT15M")}}
            }),
        )
        .await;
        eprintln!("Calendar/set: {made:#}");
        let second = made["created"]["second"]["id"].as_str().unwrap().to_owned();

        let mut weekly = live_event("live-weekly", &[&home], "Weekly");
        weekly["recurrenceRule"] =
            json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 5});
        weekly["recurrenceOverrides"] = json!({"2027-04-08T10:00:00": {"excluded": true}});
        let mut day = live_event("live-day", &[&second], "Holiday");
        day["start"] = json!("2027-04-02T00:00:00");
        day["showWithoutTime"] = json!(true);
        day["duration"] = json!("P1D");
        day.as_object_mut().unwrap().remove("timeZone");
        let mut defaults = live_event("live-defaults", &[&home], "Defaults");
        defaults["useDefaultAlerts"] = json!(true);
        let created = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "create": {
                    "standup": live_event("live-standup", &[&home], "Standup"),
                    "weekly": weekly, "day": day, "defaults": defaults,
                    "both": live_event("live-both", &[&home, &second], "Both"),
                }
            }),
        )
        .await;
        eprintln!("CalendarEvent/set: {created:#}");
        let id_of = |key: &str| created["created"][key]["id"].as_str().map(str::to_owned);
        let both = id_of("both").is_some();

        let synced = sync().await.unwrap();
        assert!(synced.changed && synced.new_events.is_empty());
        let mut expected = vec![
            ("Defaults".to_owned(), home_name.clone()),
            ("Holiday".to_owned(), "Second".to_owned()),
            ("Standup".to_owned(), home_name.clone()),
            ("Weekly".to_owned(), home_name.clone()),
        ];
        if both {
            expected.push(("Both".to_owned(), home_name.clone()));
        }
        expected.sort();
        assert_eq!(shown_events(&ctx).await, expected);
        assert_eq!(alarm_triggers(&ctx, "Defaults").await, ["-PT15M"]);
        let weekly_raw: String = ctx
            .calendar_db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT ical_raw FROM calendar_events WHERE summary = 'Weekly'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        eprintln!("weekly: {weekly_raw}");
        assert!(weekly_raw.contains("RRULE:FREQ=WEEKLY;COUNT=5"));
        assert!(weekly_raw.contains("EXDATE"));
        let shown_calendars = ctx
            .calendar_db
            .read(move |conn| repo::caldav::connection_calendars(conn, connection))
            .await
            .unwrap()
            .into_iter()
            .map(|calendar| {
                (
                    calendar.display_name,
                    calendar.color,
                    calendar.enabled,
                    calendar.read_only,
                )
            })
            .collect::<Vec<_>>();
        eprintln!("calendars here: {shown_calendars:?}");
        // Shown in its color, and the user's own, to write in.
        assert!(shown_calendars.contains(&(
            Some("Second".into()),
            Some("#ff0000".into()),
            true,
            false
        )));

        // Nothing changed: nothing reads differently, even where the server
        // moved its state on.
        for _ in 0..3 {
            let synced = sync().await.unwrap();
            assert!(!synced.changed, "{synced:?}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        // Changes there come here, and the event that came is told of.
        let changed = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "update": {id_of("standup").unwrap(): {"title": "Standup moved"}},
                "destroy": [id_of("day").unwrap()],
                "create": {"late": live_event("live-late", &[&second], "Late")}
            }),
        )
        .await;
        eprintln!("changed: {changed:#}");
        let synced = sync().await.unwrap();
        assert!(synced.changed);
        let new = synced
            .new_events
            .iter()
            .map(|event| event.summary.as_deref());
        assert_eq!(new.collect::<Vec<_>>(), [Some("Late")]);
        let shown = shown_events(&ctx).await;
        assert!(shown.contains(&("Standup moved".into(), home_name.clone())));
        assert!(shown.contains(&("Late".into(), "Second".into())));
        assert!(
            !shown
                .iter()
                .any(|(title, _)| title == "Holiday" || title == "Standup")
        );

        // New default alerts change the events that take them.
        on_calendars(
            &c,
            "Calendar/set",
            json!({"accountId": account, "update": {home.clone(): {"defaultAlertsWithTime": alert("-PT30M")}}}),
        )
        .await;
        assert!(sync().await.unwrap().changed);
        assert_eq!(alarm_triggers(&ctx, "Defaults").await, ["-PT30M"]);

        // Hidden there, a calendar's events don't show here.
        on_calendars(
            &c,
            "Calendar/set",
            json!({"accountId": account, "update": {second.clone(): {"isVisible": false}}}),
        )
        .await;
        assert!(sync().await.unwrap().changed);
        let shown = shown_events(&ctx).await;
        assert!(
            !shown.iter().any(|(_, calendar)| calendar == "Second"),
            "{shown:?}"
        );
        assert!(shown.contains(&("Standup moved".into(), home_name.clone())));

        // Unsubscribed there, if the server lets the user, its events go.
        let unsubscribed = on_calendars(
            &c,
            "Calendar/set",
            json!({"accountId": account, "update": {second.clone(): {"isSubscribed": false, "isVisible": true}}}),
        )
        .await;
        eprintln!("unsubscribed: {unsubscribed:#}");
        sync().await.unwrap();
        if unsubscribed["updated"].get(&second).is_some() {
            let calendars_here = ctx
                .calendar_db
                .read(move |conn| repo::caldav::connection_calendars(conn, connection))
                .await
                .unwrap();
            assert!(
                calendars_here
                    .iter()
                    .all(|calendar| calendar.display_name.as_deref() != Some("Second"))
            );
            on_calendars(
                &c,
                "Calendar/set",
                json!({"accountId": account, "update": {second.clone(): {"isSubscribed": true}}}),
            )
            .await;
            assert!(sync().await.unwrap().changed);
            assert!(
                shown_events(&ctx)
                    .await
                    .contains(&("Late".into(), "Second".into()))
            );
        }

        // Destroyed there, a calendar goes with its events.
        let destroyed = on_calendars(
            &c,
            "Calendar/set",
            json!({"accountId": account, "destroy": [second.clone()], "onDestroyRemoveEvents": true}),
        )
        .await;
        eprintln!("destroyed: {destroyed:#}");
        assert!(sync().await.unwrap().changed);
        let shown = shown_events(&ctx).await;
        assert!(!shown.iter().any(|(title, _)| title == "Late"), "{shown:?}");
        let mut expected = vec![
            ("Defaults".to_owned(), home_name.clone()),
            ("Standup moved".to_owned(), home_name.clone()),
            ("Weekly".to_owned(), home_name.clone()),
        ];
        if both {
            expected.push(("Both".to_owned(), home_name.clone()));
        }
        expected.sort();
        assert_eq!(shown, expected);
        // And another sync after it changes nothing.
        assert!(!sync().await.unwrap().changed);
    }
}

mod edits {
    use super::*;

    /// The server's id of the event `id` here.
    async fn remote_id(ctx: &SyncCtx, id: i64) -> String {
        event_row(ctx, id).await.caldav_href.unwrap()
    }

    /// The uids of the events of the account of `c`.
    async fn uids_there(c: &ConnectedClient) -> Vec<String> {
        let account = calendars::remote_account(c).unwrap();
        on_calendars(
            c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        let found = on_calendars(c, "CalendarEvent/query", json!({"accountId": account})).await;
        let events = on_calendars(
            c,
            "CalendarEvent/get",
            json!({"accountId": account, "ids": found["ids"], "properties": ["uid"]}),
        )
        .await;
        events["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["uid"].as_str().unwrap().to_owned())
            .collect()
    }

    /// How many messages the mail account of `c` holds.
    async fn messages_there(c: &ConnectedClient) -> u64 {
        let using = ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"];
        let arguments = json!({"accountId": c.account_id, "calculateTotal": true});
        match c
            .calls(&using, vec![("Email/query", arguments)])
            .await
            .unwrap()
            .pop()
        {
            Some(client::Answer::Done(answer)) => answer["total"].as_u64().unwrap(),
            other => panic!("Email/query: {other:?}"),
        }
    }

    /// Syncs the calendars of `connection` on `c` with the changes made here
    /// that go to them, as the account's calendar task routes them, which the
    /// server must all take.
    async fn upload_to(
        ctx: &SyncCtx,
        c: &ConnectedClient,
        connection: i64,
        me: &str,
    ) -> crate::caldav::sync::Synced {
        let pushes = ctx
            .calendar_db
            .read(move |conn| {
                let own = repo::sender_identities::OwnAddresses::default();
                let mut routes = crate::caldav::route::pending(conn, 1, &[], &own)?;
                Ok(routes.pushes.remove(&connection).unwrap_or_default())
            })
            .await
            .unwrap();
        let place = Place::of(c).unwrap();
        let synced = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &pushes, me)
            .await
            .unwrap();
        eprintln!("synced: {synced:?}");
        assert_eq!(synced.calendar_error, None);
        synced
    }

    /// A new event made here in the account's default calendar, as the app
    /// makes one, at `start` for an hour.
    async fn made_here(
        ctx: &SyncCtx,
        uid: &'static str,
        title: &'static str,
        organizer: String,
        attendees: Vec<crate::models::EventAttendee>,
        start: i64,
    ) -> i64 {
        ctx.calendar_db
            .write(move |conn| {
                let calendar = repo::caldav::default_calendar(conn, 1)?.unwrap();
                let id = repo::calendar::insert_local(
                    conn,
                    1,
                    Some(calendar.id),
                    uid,
                    title,
                    Some("Room 4"),
                    None,
                    None,
                    None,
                    &organizer,
                    &attendees,
                    start,
                    start + 3_600_000,
                    false,
                )?;
                repo::calendar::mark_dirty(conn, id)?;
                Ok(id)
            })
            .await
            .unwrap()
    }

    /// The events here whose titles start "Live", as [`events_here`] tells them.
    async fn live_events_here(ctx: &SyncCtx) -> Vec<(String, bool, bool)> {
        let mut events = events_here(ctx).await;
        events.retain(|(title, _, _)| title.starts_with("Live"));
        events
    }

    /// Events made, changed and deleted here go to a real Stalwart or Cyrus and
    /// come back as the server keeps them, with a second disposable account of
    /// the server as a guest, named by FLECTAR_CONTACTS_TEST_OTHER_USER and
    /// FLECTAR_CONTACTS_TEST_OTHER_PASSWORD.
    #[tokio::test]
    #[ignore = "needs two disposable Stalwart or Cyrus accounts on loopback"]
    async fn real_server_calendar_edits_go_up_and_come_back() {
        use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let (_, other_user, other_password) = real_server(
            "FLECTAR_CONTACTS_TEST_OTHER_USER",
            "FLECTAR_CONTACTS_TEST_OTHER_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let other = client::connect_with(&other_user, &other_user, &other_password, &url, None)
            .await
            .unwrap();
        clear_events(&other).await;
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let me = calendar_address(&c).await;
        let guest = calendar_address(&other).await;
        let (_dir, ctx, _config) = fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        let connection = jmap_connection(&ctx).await.unwrap().id;
        upload_to(&ctx, &c, connection, &me).await;

        // New events here go to the server's default calendar.
        let listed = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        eprintln!("calendars: {listed:#}");
        let listed = listed["list"].as_array().unwrap();
        let home = listed
            .iter()
            .find(|calendar| calendar["isDefault"] == true)
            .unwrap_or(&listed[0])["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let default = ctx
            .calendar_db
            .read(|conn| repo::caldav::default_calendar(conn, 1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(default.url, home);
        assert!(!default.read_only);

        // An event made here goes up, and is the server's from then on.
        let planning = made_here(
            &ctx,
            "live-planning@this.device",
            "Live planning",
            me.clone(),
            Vec::new(),
            1_806_566_400_000,
        )
        .await;
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        let planning_there = remote_id(&ctx, planning).await;
        let kept = event_there(&c, &planning_there).await.unwrap();
        eprintln!("planning: {kept:#}");
        assert_eq!(kept["uid"], "live-planning@this.device");
        assert_eq!(kept["title"], "Live planning");
        assert_eq!(kept["calendarIds"], json!({home.clone(): true}));
        assert!(
            kept["locations"]
                .as_object()
                .unwrap()
                .values()
                .any(|location| location["name"] == "Room 4")
        );
        assert!(!waits_to_go_up(&ctx, planning).await);
        // Nothing goes up again.
        assert!(!upload_to(&ctx, &c, connection, &me).await.changed);

        // An edit here and one there of something else both stay.
        retitle(&ctx, "Live planning", "Live planning moved").await;
        on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "update": {planning_there.clone(): {"description": "Bring notes"}}
            }),
        )
        .await;
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        let kept = event_there(&c, &planning_there).await.unwrap();
        assert_eq!(kept["title"], "Live planning moved");
        assert_eq!(kept["description"], "Bring notes");
        let row = event_row(&ctx, planning).await;
        assert_eq!(row.event.summary.as_deref(), Some("Live planning moved"));
        assert_eq!(row.event.description.as_deref(), Some("Bring notes"));
        assert!(!waits_to_go_up(&ctx, planning).await);

        // Edits of the same thing there and here: the server's copy wins, and
        // the edit stays as an event of this device.
        let mut events = ctx.bus.subscribe();
        retitle(&ctx, "Live planning moved", "Live planning mine").await;
        on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "update": {planning_there.clone(): {"title": "Live planning theirs"}}
            }),
        )
        .await;
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        assert_eq!(
            event_there(&c, &planning_there).await.unwrap()["title"],
            "Live planning theirs"
        );
        assert_eq!(
            live_events_here(&ctx).await,
            [
                (
                    "Live planning mine (conflict copy)".to_owned(),
                    false,
                    false
                ),
                ("Live planning theirs".to_owned(), true, false)
            ]
        );
        assert_eq!(
            conflicts_told(&mut events),
            [(planning, Some("Live planning mine".to_owned()))]
        );

        // Two occurrences of a series change one after the other.
        let mut weekly = live_event("live-weekly", &[&home], "Live weekly");
        weekly["recurrenceRule"] =
            json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 5});
        let created = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "create": {"weekly": weekly}
            }),
        )
        .await;
        let weekly_there = created["created"]["weekly"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        let weekly = event_id(&ctx, "Live weekly").await;
        let renamed = |occurrence: i64, title: &str| QueuedOccurrence {
            event_id: weekly,
            occurrence,
            change: Some(OccurrenceChange {
                summary: Some(title.to_owned()),
                ..OccurrenceChange::default()
            }),
            at: 1_797_000_000_000,
            schedule: false,
        };
        // 8 and 15 April at 10:00 in Madrid.
        for (occurrence, title) in [
            (1_807_171_200_000, "Live moved"),
            (1_807_776_000_000, "Live later"),
        ] {
            let row = event_row(&ctx, weekly).await;
            let changed = calendars::change_occurrence(
                &ctx.calendar_db,
                &ctx.bus,
                &Place::of(&c).unwrap(),
                connection,
                &row,
                &renamed(occurrence, title),
            )
            .await
            .unwrap();
            assert!(changed, "{title}");
        }
        let kept = event_there(&c, &weekly_there).await.unwrap();
        eprintln!("weekly: {kept:#}");
        let overrides = &kept["recurrenceOverrides"];
        assert_eq!(overrides["2027-04-08T10:00:00"]["title"], "Live moved");
        assert_eq!(overrides["2027-04-15T10:00:00"]["title"], "Live later");
        let row = event_row(&ctx, weekly).await;
        let raw = row.ical_raw.unwrap();
        assert!(raw.contains("SUMMARY:Live moved") && raw.contains("SUMMARY:Live later"));
        assert_eq!(row.event.summary.as_deref(), Some("Live weekly"));
        assert!(!waits_to_go_up(&ctx, weekly).await);

        // A deletion here goes, unless the event changed there since.
        let theirs = event_id(&ctx, "Live planning theirs").await;
        ctx.calendar_db
            .write(move |conn| {
                repo::calendar::mark_deleted(conn, theirs)?;
                repo::calendar::mark_deleted(conn, weekly)
            })
            .await
            .unwrap();
        on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "update": {weekly_there.clone(): {"title": "Live weekly renamed"}}
            }),
        )
        .await;
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        assert_eq!(event_there(&c, &planning_there).await, None);
        assert_eq!(
            event_there(&c, &weekly_there).await.unwrap()["title"],
            "Live weekly renamed"
        );
        assert_eq!(
            live_events_here(&ctx).await,
            [
                (
                    "Live planning mine (conflict copy)".to_owned(),
                    false,
                    false
                ),
                ("Live weekly renamed".to_owned(), true, false)
            ]
        );

        // A meeting made here goes up as the user's, and the server tells the
        // guest nothing: the app invites them itself.
        let messages = messages_there(&other).await;
        let meeting = made_here(
            &ctx,
            "live-meeting@this.device",
            "Live meeting",
            me.clone(),
            vec![crate::models::EventAttendee {
                email: guest.clone(),
                name: None,
                partstat: Some("NEEDS-ACTION".to_owned()),
                answered_at: None,
                role: None,
                cutype: None,
            }],
            1_807_776_000_000,
        )
        .await;
        assert!(upload_to(&ctx, &c, connection, &me).await.changed);
        let kept = event_there(&c, &remote_id(&ctx, meeting).await)
            .await
            .unwrap();
        eprintln!("meeting: {kept:#}");
        assert_eq!(kept["isOrigin"], true);
        assert_eq!(
            kept["organizerCalendarAddress"]
                .as_str()
                .unwrap()
                .to_ascii_lowercase(),
            format!("mailto:{me}")
        );
        let invited = kept["participants"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|participant| participant["calendarAddress"].as_str())
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        assert!(invited.contains(&format!("mailto:{guest}")), "{invited:?}");
        tokio::time::sleep(Duration::from_secs(3)).await;
        let guest_has = uids_there(&other).await;
        assert!(
            !guest_has
                .iter()
                .any(|uid| uid == "live-meeting@this.device"),
            "{guest_has:?}"
        );
        assert_eq!(messages_there(&other).await, messages);

        // An event also in a calendar that doesn't show here stays in it when
        // it's deleted here, on a server that keeps an event in more than one.
        let made = on_calendars(
            &c,
            "Calendar/set",
            json!({
                "accountId": account,
                "create": {"archive": {"name": "Live archive", "isSubscribed": false, "isVisible": false}}
            }),
        )
        .await;
        eprintln!("archive: {made:#}");
        // Cyrus keeps the user subscribed to their own calendars, and an event
        // in one calendar.
        let archive = made["created"]["archive"]["id"].as_str().map(str::to_owned);
        let created =
            match &archive {
                Some(archive) => on_calendars(
                    &c,
                    "CalendarEvent/set",
                    json!({
                        "accountId": account, "sendSchedulingMessages": false,
                        "create": {"both": live_event("live-both", &[&home, archive], "Live both")}
                    }),
                )
                .await,
                None => json!({}),
            };
        eprintln!("both: {created:#}");
        if let (Some(archive), Some(both_there)) =
            (&archive, created["created"]["both"]["id"].as_str())
        {
            let both_there = both_there.to_owned();
            assert!(upload_to(&ctx, &c, connection, &me).await.changed);
            let both = event_id(&ctx, "Live both").await;
            ctx.calendar_db
                .write(move |conn| repo::calendar::mark_deleted(conn, both))
                .await
                .unwrap();
            assert!(upload_to(&ctx, &c, connection, &me).await.changed);
            let kept = event_there(&c, &both_there).await.unwrap();
            eprintln!("both kept: {kept:#}");
            assert_eq!(kept["calendarIds"], json!({archive.as_str(): true}));
            assert!(
                !live_events_here(&ctx)
                    .await
                    .iter()
                    .any(|(title, _, waits)| title == "Live both" && *waits)
            );
        } else {
            eprintln!("this server keeps an event in one calendar");
        }

        // And nothing changes after.
        for _ in 0..3 {
            assert!(!upload_to(&ctx, &c, connection, &me).await.changed);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

mod new_events {
    use super::*;

    /// Syncs the calendars as the account's task does, with the app's
    /// default reminder of 15 minutes for events that have none.
    async fn upload(
        ctx: &SyncCtx,
        c: &ConnectedClient,
        connection: i64,
        me: &str,
    ) -> crate::caldav::sync::Synced {
        let pushes = ctx
            .calendar_db
            .read(move |conn| {
                let own = repo::sender_identities::OwnAddresses::default();
                let mut routes = crate::caldav::route::pending(conn, 1, &[15], &own)?;
                Ok(routes.pushes.remove(&connection).unwrap_or_default())
            })
            .await
            .unwrap();
        let place = Place::of(c).unwrap();
        let synced = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &pushes, me)
            .await
            .unwrap();
        eprintln!("synced: {synced:?}");
        assert_eq!(synced.calendar_error, None);
        synced
    }

    async fn event_there(c: &ConnectedClient, account: &str, remote: &str) -> Value {
        let mut answer = on_calendars(
            c,
            "CalendarEvent/get",
            json!({"accountId": account, "ids": [remote]}),
        )
        .await;
        answer["list"].as_array_mut().unwrap().pop().unwrap()
    }

    fn has_icalendar(value: &Value) -> bool {
        match value {
            Value::Object(map) => map
                .iter()
                .any(|(key, value)| key == "iCalendar" || has_icalendar(value)),
            Value::Array(values) => values.iter().any(has_icalendar),
            _ => false,
        }
    }

    /// A timed event made here goes up with its default reminder, and so
    /// does an edit of it.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_takes_new_events_with_their_reminders() {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let me = calendar_address(&c).await;
        let (_dir, ctx, _config) = fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        let connection = jmap_connection(&ctx).await.unwrap().id;
        upload(&ctx, &c, connection, &me).await;

        let id = ctx
            .calendar_db
            .write(move |conn| {
                let calendar = repo::caldav::default_calendar(conn, 1)?.unwrap();
                let id = repo::calendar::insert_local(
                    conn,
                    1,
                    Some(calendar.id),
                    "live-reminder@this.device",
                    "Live reminder",
                    Some("Room 4"),
                    None,
                    None,
                    None,
                    "",
                    &[],
                    1_806_566_400_000,
                    1_806_570_000_000,
                    false,
                )?;
                repo::calendar::mark_dirty(conn, id)?;
                Ok(id)
            })
            .await
            .unwrap();
        assert!(upload(&ctx, &c, connection, &me).await.changed);
        let remote = event_row(&ctx, id).await.caldav_href.unwrap();
        let kept = event_there(&c, &account, &remote).await;
        eprintln!("kept: {kept:#}");
        assert_eq!(kept["title"], "Live reminder");
        let alerts = kept["alerts"].as_object().unwrap();
        assert_eq!(alerts.len(), 1);
        let alert = alerts.values().next().unwrap();
        assert_eq!(alert["trigger"]["offset"], "-PT15M");
        assert!(!has_icalendar(&kept));
        assert!(!waits_to_go_up(&ctx, id).await);

        retitle(&ctx, "Live reminder", "Live reminder moved").await;
        assert!(upload(&ctx, &c, connection, &me).await.changed);
        let kept = event_there(&c, &account, &remote).await;
        eprintln!("edited: {kept:#}");
        assert_eq!(kept["title"], "Live reminder moved");
        assert_eq!(kept["alerts"].as_object().unwrap().len(), 1);
        assert!(!waits_to_go_up(&ctx, id).await);
    }
}

mod reminders {
    use super::*;

    use crate::calendar::alarms::{self, Trigger};

    async fn sync_up(ctx: &SyncCtx, c: &ConnectedClient, connection: i64, me: &str) {
        let pushes = ctx
            .calendar_db
            .read(move |conn| {
                let own = repo::sender_identities::OwnAddresses::default();
                let mut routes = crate::caldav::route::pending(conn, 1, &[], &own)?;
                Ok(routes.pushes.remove(&connection).unwrap_or_default())
            })
            .await
            .unwrap();
        let place = Place::of(c).unwrap();
        let synced = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &pushes, me)
            .await
            .unwrap();
        assert_eq!(synced.calendar_error, None);
    }

    async fn event_there(c: &ConnectedClient, account: &str, remote: &str) -> Value {
        let mut answer = on_calendars(
            c,
            "CalendarEvent/get",
            json!({"accountId": account, "ids": [remote]}),
        )
        .await;
        answer["list"].as_array_mut().unwrap().pop().unwrap()
    }

    async fn acknowledged(
        ctx: &SyncCtx,
        c: &ConnectedClient,
        connection: i64,
        id: i64,
        (occurrence, at, until): (i64, i64, Option<i64>),
    ) -> bool {
        let row = event_row(ctx, id).await;
        let queued = crate::caldav::task::QueuedAcknowledgement {
            event_id: id,
            occurrence,
            at,
            until,
        };
        let place = Place::of(c).unwrap();
        calendars::acknowledge(
            &ctx.calendar_db,
            &ctx.bus,
            &place,
            connection,
            &row,
            &queued,
        )
        .await
        .unwrap()
    }

    async fn reminds(
        ctx: &SyncCtx,
        c: &ConnectedClient,
        connection: i64,
        id: i64,
        minutes: &[i64],
    ) -> bool {
        let row = event_row(ctx, id).await;
        let place = Place::of(c).unwrap();
        calendars::remind(
            &ctx.calendar_db,
            &ctx.bus,
            &place,
            connection,
            &row,
            minutes,
        )
        .await
        .unwrap()
    }

    fn alert(offset: &str) -> Value {
        json!({
            "@type": "Alert", "action": "display",
            "trigger": {"@type": "OffsetTrigger", "relativeTo": "start", "offset": offset}
        })
    }

    /// The alerts of `event` that snooze none, and those that do.
    fn split(event: &Value) -> (Vec<(String, Value)>, Vec<Value>) {
        let mut own = Vec::new();
        let mut snoozes = Vec::new();
        for (id, alert) in event["alerts"].as_object().into_iter().flatten() {
            let snooze = alert["relatedTo"]
                .as_object()
                .is_some_and(|related| related.values().any(|r| r["relation"]["snooze"] == true));
            if snooze {
                snoozes.push(alert.clone());
            } else {
                own.push((id.clone(), alert.clone()));
            }
        }
        (own, snoozes)
    }

    fn offsets(event: &Value) -> Vec<String> {
        let mut offsets: Vec<String> = split(event)
            .0
            .iter()
            .map(|(_, alert)| alert["trigger"]["offset"].as_str().unwrap().to_owned())
            .collect();
        offsets.sort();
        offsets
    }

    async fn copy_here(ctx: &SyncCtx, id: i64) -> String {
        event_row(ctx, id).await.ical_raw.unwrap()
    }

    /// Reminders dismissed and snoozed here, and reminders chosen here, go to
    /// a real Stalwart or Cyrus as the user's own and come back, for a plain
    /// event, a series with a moved occurrence and an event that takes its
    /// calendar's defaults.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_reminders_dismissed_snoozed_and_chosen_here() {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let me = calendar_address(&c).await;
        let (_dir, ctx, _config) = fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        let connection = jmap_connection(&ctx).await.unwrap().id;
        sync_up(&ctx, &c, connection, &me).await;

        let listed = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        let listed = listed["list"].as_array().unwrap();
        let home = listed
            .iter()
            .find(|calendar| calendar["isDefault"] == true)
            .unwrap_or(&listed[0])["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let set = on_calendars(
            &c,
            "Calendar/set",
            json!({"accountId": account, "update": {home.clone(): {
                "defaultAlertsWithTime": {"d1": alert("-PT10M")}
            }}}),
        )
        .await;
        assert!(set["notUpdated"].is_null(), "{set}");
        let event = |uid: &str, title: &str| {
            json!({
                "@type": "Event", "version": "2.0", "uid": uid, "title": title,
                "calendarIds": {home.clone(): true},
                "start": "2027-04-01T10:00:00", "timeZone": "Europe/Madrid", "duration": "PT1H",
                "useDefaultAlerts": false
            })
        };
        let mut review = event("live-4b-review", "Live review");
        review["alerts"] = json!({"a1": alert("-PT15M")});
        let mut weekly = event("live-4b-weekly", "Live weekly");
        weekly["alerts"] = json!({"w1": alert("-PT15M")});
        weekly["recurrenceRule"] =
            json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 5});
        weekly["recurrenceOverrides"] =
            json!({"2027-04-08T10:00:00": {"start": "2027-04-08T12:00:00"}});
        let mut defaults = event("live-4b-defaults", "Live defaults");
        defaults["useDefaultAlerts"] = json!(true);
        let created = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({
                "accountId": account, "sendSchedulingMessages": false,
                "create": {"review": review, "weekly": weekly, "defaults": defaults}
            }),
        )
        .await;
        assert!(created["notCreated"].is_null(), "{created}");
        let remote = |key: &str| created["created"][key]["id"].as_str().unwrap().to_owned();
        let (review_there, weekly_there, defaults_there) =
            (remote("review"), remote("weekly"), remote("defaults"));
        sync_up(&ctx, &c, connection, &me).await;
        let review = event_id(&ctx, "Live review").await;
        let weekly = event_id(&ctx, "Live weekly").await;
        let defaults = event_id(&ctx, "Live defaults").await;

        // Dismissed here at 07:46 UTC, after it went off at 07:45.
        assert!(acknowledged(&ctx, &c, connection, review, (0, 1_806_565_560_000, None)).await);
        let kept = event_there(&c, &account, &review_there).await;
        eprintln!("dismissed: {kept:#}");
        let (own, snoozes) = split(&kept);
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].1["acknowledged"], "2027-04-01T07:46:00Z");
        assert!(snoozes.is_empty());
        assert!(
            copy_here(&ctx, review)
                .await
                .contains("ACKNOWLEDGED:20270401T074600Z")
        );
        // An older dismissal tells nothing.
        assert!(!acknowledged(&ctx, &c, connection, review, (0, 1_806_565_500_000, None)).await);

        // Snoozed at 07:47 until 07:52.
        assert!(
            acknowledged(
                &ctx,
                &c,
                connection,
                review,
                (0, 1_806_565_620_000, Some(1_806_565_920_000))
            )
            .await
        );
        let kept = event_there(&c, &account, &review_there).await;
        eprintln!("snoozed: {kept:#}");
        let (own, snoozes) = split(&kept);
        assert_eq!(own[0].1["acknowledged"], "2027-04-01T07:47:00Z");
        assert_eq!(snoozes.len(), 1);
        assert_eq!(snoozes[0]["trigger"]["when"], "2027-04-01T07:52:00Z");
        assert_eq!(
            snoozes[0]["relatedTo"][own[0].0.as_str()]["relation"]["snooze"],
            true
        );
        let copy = copy_here(&ctx, review).await;
        let found = alarms::parse(&copy).of(None, None).unwrap();
        assert!(
            found
                .iter()
                .any(|alarm| alarm.snooze && alarm.trigger == Trigger::At(1_806_565_920_000)),
            "{copy}"
        );
        // Dismissed when it came back: the snooze goes.
        assert!(acknowledged(&ctx, &c, connection, review, (0, 1_806_565_980_000, None)).await);
        let kept = event_there(&c, &account, &review_there).await;
        let (own, snoozes) = split(&kept);
        assert_eq!(own[0].1["acknowledged"], "2027-04-01T07:53:00Z");
        assert!(snoozes.is_empty(), "{kept:#}");

        // Reminders chosen here.
        assert!(reminds(&ctx, &c, connection, review, &[30, 5]).await);
        let kept = event_there(&c, &account, &review_there).await;
        eprintln!("chosen: {kept:#}");
        assert_eq!(offsets(&kept), ["-PT30M", "-PT5M"]);
        // False is the default, which a server may leave out.
        assert_ne!(kept["useDefaultAlerts"], true, "{kept:#}");
        assert!(reminds(&ctx, &c, connection, review, &[5, 30]).await);

        // A series: the moved occurrence stays as it is.
        let before = event_there(&c, &account, &weekly_there).await;
        eprintln!("weekly: {before:#}");
        assert!(reminds(&ctx, &c, connection, weekly, &[30]).await);
        let kept = event_there(&c, &account, &weekly_there).await;
        eprintln!("weekly chosen: {kept:#}");
        assert_eq!(offsets(&kept), ["-PT30M"]);
        assert_eq!(kept["recurrenceOverrides"], before["recurrenceOverrides"]);
        // An occurrence's reminder, 15 April at 10:00 in Madrid, snoozed:
        // on the series, back for that occurrence only.
        let occurrence = 1_807_776_000_000;
        assert!(
            acknowledged(
                &ctx,
                &c,
                connection,
                weekly,
                (occurrence, 1_807_775_160_000, Some(1_807_775_520_000))
            )
            .await
        );
        let kept = event_there(&c, &account, &weekly_there).await;
        eprintln!("weekly snoozed: {kept:#}");
        assert_eq!(kept["recurrenceOverrides"], before["recurrenceOverrides"]);
        let (own, snoozes) = split(&kept);
        assert_eq!(own[0].1["acknowledged"], "2027-04-15T07:46:00Z");
        assert_eq!(snoozes.len(), 1);
        let copy = copy_here(&ctx, weekly).await;
        let found = alarms::parse(&copy);
        let back = |start: i64| {
            found
                .of(Some(start), Some((start, start + 3_600_000)))
                .unwrap()
                .iter()
                .any(|alarm| alarm.snooze)
        };
        assert!(back(occurrence), "{copy}");
        assert!(!back(1_808_380_800_000), "{copy}");
        // Dismissed when it came back: the snooze goes, and the moved
        // occurrence goes along as it was.
        assert!(
            acknowledged(
                &ctx,
                &c,
                connection,
                weekly,
                (occurrence, 1_807_775_580_000, None)
            )
            .await
        );
        let kept = event_there(&c, &account, &weekly_there).await;
        eprintln!("weekly dismissed: {kept:#}");
        assert_eq!(kept["recurrenceOverrides"], before["recurrenceOverrides"]);
        let (own, snoozes) = split(&kept);
        assert_eq!(own[0].1["acknowledged"], "2027-04-15T07:53:00Z");
        assert!(snoozes.is_empty(), "{kept:#}");

        // An event that takes the calendar's defaults.
        let kept = event_there(&c, &account, &defaults_there).await;
        eprintln!("defaults: {kept:#}");
        assert_eq!(kept["useDefaultAlerts"], true);
        assert!(copy_here(&ctx, defaults).await.contains(":-PT10M"));
        assert!(acknowledged(&ctx, &c, connection, defaults, (0, 1_806_565_860_000, None)).await);
        let kept = event_there(&c, &account, &defaults_there).await;
        eprintln!("default dismissed: {kept:#}");
        assert_eq!(kept["useDefaultAlerts"], true);
        assert_eq!(kept["alerts"]["d1"]["acknowledged"], "2027-04-01T07:51:00Z");
        assert!(reminds(&ctx, &c, connection, defaults, &[30]).await);
        let kept = event_there(&c, &account, &defaults_there).await;
        eprintln!("default replaced: {kept:#}");
        assert_ne!(kept["useDefaultAlerts"], true, "{kept:#}");
        assert_eq!(offsets(&kept), ["-PT30M"]);
        assert!(!copy_here(&ctx, defaults).await.contains(":-PT10M"));
    }
}

mod switch {
    use super::*;

    use crate::caldav;

    /// (UID, row id, its calendar's connection, switched_to, summary) of
    /// every event of the account here.
    type Row = (String, i64, Option<i64>, Option<i64>, String);

    async fn rows(ctx: &SyncCtx) -> Vec<Row> {
        ctx.calendar_db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT e.ical_uid, e.id, c.connection_id, e.switched_to,
                            COALESCE(e.summary, '')
                     FROM calendar_events e LEFT JOIN calendars c ON c.id = e.calendar_id
                     WHERE e.account_id = 1 AND e.deleted = 0
                     ORDER BY e.ical_uid, e.id",
                )?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<Row>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
    }

    const PLAIN: &str = "switch-plain@flectar.test";
    const WEEKLY: &str = "switch-weekly@flectar.test";

    /// Calendars that sync over CalDAV from a real Stalwart or Cyrus switch to
    /// its JMAP calendars, which take their events over by UID, with the
    /// reminders dismissed, the color and the hidden calendars chosen here.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_calendars_switch_from_caldav_to_jmap() {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let me = calendar_address(&c).await;
        let (_dir, ctx, _config) = fixture().await;
        // The account signs in as the server's user.
        let login = user.clone();
        ctx.db
            .write(move |conn| {
                conn.execute("UPDATE accounts SET username = ?1 WHERE id = 1", [&login])?;
                Ok(())
            })
            .await
            .unwrap();

        // Two events on the server: a plain one, and a weekly one with a
        // moved occurrence.
        let listed = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": null}),
        )
        .await;
        let listed = listed["list"].as_array().unwrap().clone();
        eprintln!(
            "calendars over JMAP: {}",
            serde_json::to_string(&listed).unwrap()
        );
        let home = listed
            .iter()
            .find(|calendar| calendar["isDefault"] == true)
            .unwrap_or(&listed[0]);
        let home_id = home["id"].as_str().unwrap().to_owned();
        let home_name = home["name"].as_str().unwrap_or_default().to_owned();
        let set = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({"accountId": account, "create": {
                "plain": {
                    "@type": "Event", "version": "2.0", "uid": PLAIN,
                    "calendarIds": {home_id.clone(): true},
                    "title": "Plain", "start": "2027-03-01T09:00:00",
                    "timeZone": "Europe/Madrid", "duration": "PT1H",
                },
                "weekly": {
                    "@type": "Event", "version": "2.0", "uid": WEEKLY,
                    "calendarIds": {home_id.clone(): true},
                    "title": "Weekly", "start": "2027-03-02T10:00:00",
                    "timeZone": "Europe/Madrid", "duration": "PT30M",
                    "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "weekly", "count": 4},
                    "recurrenceOverrides": {"2027-03-09T10:00:00": {"start": "2027-03-09T11:00:00"}},
                },
            }}),
        )
        .await;
        assert!(set["notCreated"].is_null(), "{set}");
        let created: Vec<String> = ["plain", "weekly"]
            .iter()
            .map(|key| set["created"][key]["id"].as_str().unwrap().to_owned())
            .collect();

        // The account syncs them over CalDAV first, as the user signs in.
        let root = format!("{url}/");
        let transport = caldav::HttpTransport::new(
            crate::net::proxy::Owner::Account(1),
            caldav::DavAuth::Basic(user.clone(), password.clone()),
            &root,
        )
        .unwrap();
        let discovery = match caldav::discovery::discover(&transport, &root).await {
            Ok(discovery) => discovery,
            Err(error) => {
                eprintln!("discovery at the root: {error}");
                caldav::discovery::discover(&transport, &format!("{url}/.well-known/caldav"))
                    .await
                    .unwrap()
            }
        };
        eprintln!(
            "calendars over CalDAV: {:?}",
            discovery
                .calendars
                .iter()
                .map(|calendar| (&calendar.url, &calendar.display_name))
                .collect::<Vec<_>>()
        );
        let mut connection = repo::caldav::ConnectionConfig {
            id: 0,
            account_id: 1,
            kind: crate::models::CalendarConnectionKind::Generic,
            base_url: root.clone(),
            username: user.clone(),
            principal_url: discovery.principal_url.clone(),
            home_set_url: Some(discovery.home_set_url.clone()),
            enabled: true,
            last_error: None,
        };
        let found = discovery.calendars.clone();
        let caldav_id = ctx
            .calendar_db
            .write(move |conn| {
                connection.id = repo::caldav::insert_connection(conn, &connection)?;
                crate::store_discovered_calendars(conn, &connection, &found, &[])?;
                Ok(connection.id)
            })
            .await
            .unwrap();
        let synced = caldav::sync::sync_connection(
            &ctx.calendar_db,
            &ctx.bus,
            &transport,
            1,
            caldav_id,
            &me,
            &[],
            None,
        )
        .await
        .unwrap();
        assert!(synced.calendar_error.is_none(), "{synced:?}");
        let before = rows(&ctx).await;
        eprintln!("over CalDAV: {before:?}");
        let id_of = |rows: &[Row], uid: &str| {
            let found: Vec<&Row> = rows.iter().filter(|row| row.0 == uid).collect();
            assert_eq!(found.len(), 1, "{uid} in {rows:?}");
            found[0].clone()
        };
        let (plain, weekly) = (id_of(&before, PLAIN).1, id_of(&before, WEEKLY).1);
        assert_eq!(id_of(&before, PLAIN).2, Some(caldav_id));

        // Dismissed here, with a color and hidden calendars chosen here.
        let named = home_name.clone();
        ctx.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO calendar_reminders
                       (event_id, occurrence, account_id, due_at, ends_at, dismissed_at)
                     VALUES (?1, 0, 1, 10, 20, 15)",
                    [plain],
                )?;
                for calendar in repo::caldav::connection_calendars(conn, caldav_id)? {
                    let home =
                        calendar.display_name.as_deref().map(str::trim) == Some(named.trim());
                    if home {
                        repo::caldav::set_calendar_color(conn, calendar.id, "#123456", true)?;
                        repo::caldav::set_default_calendar(conn, 1, calendar.id)?;
                    }
                }
                Ok(())
            })
            .await
            .unwrap();

        // The JMAP server's calendars give way to the CalDAV server that
        // signs in as the account does, and Settings offers the switch.
        let mut known = None;
        calendars::offer(&ctx, 1, &c, &mut known).await;
        assert!(jmap_connection(&ctx).await.is_none());
        let logins = vec![user.clone()];
        let jmap = ctx
            .calendar_db
            .write(move |conn| {
                let offer = repo::jmap_calendars::offer_of(conn, 1)?.unwrap();
                let switching: Vec<_> = repo::caldav::account_connections(conn, 1)?
                    .into_iter()
                    .filter(|connection| {
                        calendars::syncs_the_same(conn, connection, &offer.base_url, &logins)
                            .unwrap()
                    })
                    .collect();
                assert_eq!(switching.len(), 1, "{offer:?}");
                let tx = conn.transaction()?;
                let jmap = calendars::take_over(&tx, &offer, &switching)?;
                tx.commit()?;
                Ok(jmap)
            })
            .await
            .unwrap();

        // The JMAP server's first listing takes the events over by their
        // UIDs, as the same events, without telling of them as new.
        let place = Place::of(&c).unwrap();
        let synced = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, jmap, &[], &me)
            .await
            .unwrap();
        assert!(synced.new_events.is_empty(), "{:?}", synced.new_events);
        let after = rows(&ctx).await;
        eprintln!("over JMAP: {after:?}");
        assert_eq!(id_of(&after, PLAIN).1, plain);
        assert_eq!(id_of(&after, WEEKLY).1, weekly);
        assert!(
            after
                .iter()
                .all(|row| row.2 == Some(jmap) && row.3.is_none()),
            "{after:?}"
        );
        let (dismissed, carried) = ctx
            .calendar_db
            .read(move |conn| {
                let dismissed = repo::event_reminders::get(conn, plain, 0)?
                    .and_then(|state| state.dismissed_at);
                let carried = repo::caldav::connection_calendars(conn, jmap)?
                    .into_iter()
                    .map(|calendar| {
                        (
                            calendar.display_name,
                            calendar.color,
                            calendar.enabled,
                            calendar.is_default,
                        )
                    })
                    .collect::<Vec<_>>();
                Ok((dismissed, carried))
            })
            .await
            .unwrap();
        eprintln!("JMAP calendars here: {carried:?}");
        assert_eq!(dismissed, Some(15));
        assert!(
            carried.iter().any(|calendar| {
                calendar.0.as_deref().map(str::trim) == Some(home_name.trim())
                    && calendar.1.as_deref() == Some("#123456")
                    && calendar.3
            }),
            "{carried:?}"
        );
        // A pass of mail keeps them so, and the next sync finds nothing new.
        calendars::offer(&ctx, 1, &c, &mut known).await;
        assert_eq!(jmap_connection(&ctx).await.unwrap().id, jmap);
        let again = calendars::sync(&ctx.calendar_db, &ctx.bus, &place, jmap, &[], &me)
            .await
            .unwrap();
        assert!(again.new_events.is_empty(), "{:?}", again.new_events);
        assert_eq!(rows(&ctx).await, after);

        on_calendars(
            &c,
            "CalendarEvent/set",
            json!({"accountId": account, "destroy": created}),
        )
        .await;
    }
}

mod management {
    use super::*;

    use crate::models::CalendarChange;

    fn titles(shown: &[(String, String)]) -> Vec<(&str, &str)> {
        shown
            .iter()
            .map(|(title, calendar)| (title.as_str(), calendar.as_str()))
            .collect()
    }

    /// Calendars created, renamed, recolored, made the default, left out of
    /// the sync and deleted on a real Stalwart or Cyrus, as Settings does,
    /// with their events following here.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
    async fn real_server_calendars_are_managed() {
        use CalendarChange::*;
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let account = calendars::remote_account(&c).unwrap();
        clear_events(&c).await;
        let cyrus = c
            .client
            .session()
            .has_capability("https://cyrusimap.org/ns/jmap/contacts");
        let me = calendar_address(&c).await;
        let (_dir, ctx, _config) = fixture().await;
        let place = Place::of(&c).unwrap();
        let sync =
            |connection| calendars::sync(&ctx.calendar_db, &ctx.bus, &place, connection, &[], &me);
        let managed = async || {
            let listing = Listing::read(&ctx.db, &ctx.calendar_db, 1, &c).await?;
            listing.managed(&ctx.calendar_db, 1).await
        };
        let change = async |change: CalendarChange| {
            let changed = Listing::changed(&ctx.db, &ctx.calendar_db, 1, &c, None, change);
            let (changed, listing) = changed.await?;
            Result::Ok((changed, listing.managed(&ctx.calendar_db, 1).await?))
        };

        // The account's calendars sync here over JMAP.
        let _nudges = ctx.calendars.watch(1).await;
        calendars::offer(&ctx, 1, &c, &mut None).await;
        let connection = jmap_connection(&ctx).await.expect("calendars offered").id;
        sync(connection).await.unwrap();
        let listed = managed().await.unwrap();
        eprintln!("listed: {listed:?}");
        assert!(listed.has_default, "{listed:?}");
        let home = listed
            .calendars
            .iter()
            .find(|calendar| calendar.is_default)
            .expect("a default here")
            .clone();
        assert!(home.is_subscribed && home.may_write && home.calendar_id.is_some());
        eprintln!("may create: {}, cyrus: {cyrus}", listed.may_create);

        // A new calendar syncs here, with its event.
        let (changed, listed) = change(Create {
            name: "Flectar live".into(),
        })
        .await
        .unwrap();
        assert!(!changed);
        let made = calendar_named(&listed, "Flectar live").clone();
        eprintln!("made: {made:?}");
        assert!(made.is_subscribed && made.may_write && !made.is_default);
        assert!(made.may_delete);
        let set = on_calendars(
            &c,
            "CalendarEvent/set",
            json!({"accountId": account, "create": {
                "only": {
                    "@type": "Event", "version": "2.0", "uid": "manage-only@flectar.test",
                    "calendarIds": {made.id.clone(): true},
                    "title": "Only there", "start": "2027-04-01T09:00:00",
                    "timeZone": "Europe/Madrid", "duration": "PT1H",
                },
                "stays": {
                    "@type": "Event", "version": "2.0", "uid": "manage-stays@flectar.test",
                    "calendarIds": {home.id.clone(): true},
                    "title": "Stays", "start": "2027-04-02T09:00:00",
                    "timeZone": "Europe/Madrid", "duration": "PT1H",
                },
            }}),
        )
        .await;
        assert!(set["notCreated"].is_null(), "{set}");
        let only = set["created"]["only"]["id"].as_str().unwrap().to_owned();
        let stays = set["created"]["stays"]["id"].as_str().unwrap().to_owned();
        sync(connection).await.unwrap();
        let shown = shown_events(&ctx).await;
        assert!(
            titles(&shown).contains(&("Only there", "Flectar live")),
            "{shown:?}"
        );
        let listed = managed().await.unwrap();
        assert!(
            calendar_named(&listed, "Flectar live")
                .calendar_id
                .is_some()
        );

        // Renamed and recolored: the color shows here at once, and the name
        // after the next sync.
        change(Rename {
            id: made.id.clone(),
            name: "Flectar trips".into(),
        })
        .await
        .unwrap();
        let (changed, listed) = change(Recolor {
            id: made.id.clone(),
            color: "#26a269".into(),
        })
        .await
        .unwrap();
        assert!(changed);
        let trips = calendar_named(&listed, "Flectar trips");
        assert_eq!(trips.color.as_deref(), Some("#26a269"));
        let server = on_calendars(
            &c,
            "Calendar/get",
            json!({"accountId": account, "ids": [made.id.clone()]}),
        )
        .await;
        eprintln!("recolored on the server: {}", server["list"][0]);
        let color = server["list"][0]["color"].as_str().unwrap();
        assert_eq!(
            repo::jmap_calendars::color(color).as_deref(),
            Some("#26a269")
        );
        sync(connection).await.unwrap();
        let shown = shown_events(&ctx).await;
        assert!(
            titles(&shown).contains(&("Only there", "Flectar trips")),
            "{shown:?}"
        );
        // The sync after finds the color as it is.
        let here = calendars_here(&ctx, connection).await;
        assert!(
            here.contains(&(
                "Flectar trips".to_owned(),
                Some("#26a269".to_owned()),
                false
            )),
            "{here:?}"
        );

        // New events go to it, here too, once the server took it, and back.
        let (changed, listed) = change(MakeDefault {
            id: made.id.clone(),
        })
        .await
        .unwrap();
        let took = calendar_named(&listed, "Flectar trips").is_default;
        eprintln!("the server took the default: {took}");
        assert_eq!(changed, took);
        if took {
            let here = calendars_here(&ctx, connection).await;
            let defaults: Vec<_> = here.iter().filter(|calendar| calendar.2).collect();
            assert_eq!(defaults.len(), 1, "{here:?}");
            assert_eq!(defaults[0].0, "Flectar trips");
            let (changed, listed) = change(MakeDefault {
                id: home.id.clone(),
            })
            .await
            .unwrap();
            assert!(changed);
            assert!(calendar_named(&listed, &home.name).is_default);
        }
        sync(connection).await.unwrap();

        // Its events stay on the server while it doesn't sync here, but
        // Cyrus keeps the user's own calendars synced.
        let hidden = Subscribe {
            id: made.id.clone(),
            subscribed: false,
        };
        match change(hidden).await {
            Err(error) => {
                eprintln!("unsubscribing: {error}");
                assert!(cyrus, "{error}");
                assert!(
                    error.to_string().contains("always keeps it synced"),
                    "{error}"
                );
            }
            Ok((_, listed)) => {
                assert!(!calendar_named(&listed, "Flectar trips").is_subscribed);
                sync(connection).await.unwrap();
                let shown = shown_events(&ctx).await;
                assert!(
                    !shown.iter().any(|(title, _)| title == "Only there"),
                    "{shown:?}"
                );
                let shown_again = Subscribe {
                    id: made.id.clone(),
                    subscribed: true,
                };
                change(shown_again).await.unwrap();
                sync(connection).await.unwrap();
                let shown = shown_events(&ctx).await;
                assert!(
                    shown.iter().any(|(title, _)| title == "Only there"),
                    "{shown:?}"
                );
            }
        }

        // Deleted with its events, and those of other calendars stay.
        let (_, listed) = change(Delete {
            id: made.id.clone(),
        })
        .await
        .unwrap();
        assert!(
            !listed
                .calendars
                .iter()
                .any(|calendar| calendar.id == made.id)
        );
        let gone = on_calendars(
            &c,
            "CalendarEvent/get",
            json!({"accountId": account, "ids": [only.clone(), stays.clone()]}),
        )
        .await;
        eprintln!("after the delete: {gone}");
        assert_eq!(gone["notFound"], json!([only]));
        sync(connection).await.unwrap();
        let shown = shown_events(&ctx).await;
        assert!(
            !shown.iter().any(|(title, _)| title == "Only there"),
            "{shown:?}"
        );
        assert!(
            titles(&shown).contains(&("Stays", home.name.as_str())),
            "{shown:?}"
        );
        let here = calendars_here(&ctx, connection).await;
        assert_eq!(
            here.iter().filter(|calendar| calendar.2).count(),
            1,
            "{here:?}"
        );
        on_calendars(
            &c,
            "CalendarEvent/set",
            json!({"accountId": account, "destroy": [stays]}),
        )
        .await;
    }
}
