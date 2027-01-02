//! Calendars that others share with the user, a team's or another person's,
//! whose mailboxes aren't open here. Those the user subscribed to sync
//! beside the user's own, for as long as they are shared.

use super::shared_mailbox_tests::{mailbox_fixture, opened, two_accounts};
use super::*;
use crate::caldav::discovery::Rights;
use crate::jmap::calendars::{self, Asked, Place};
use crate::models::{CalendarChange, CalendarConnectionKind, CalendarOwner, JmapCalendars};
use repo::jmap_calendars::JmapConnection;

const ALICE: &str = "alice@example.test";

/// The calendars of one account, each with an event named after it.
fn holding(calendars: Vec<Value>) -> MockCalendars {
    let mut server = MockCalendars::default();
    for calendar in calendars {
        let id = calendar["id"].as_str().unwrap();
        let title = format!("In {}", calendar["name"].as_str().unwrap());
        server.put_event(calendar_event(&format!("e-{id}"), &[id], &title));
        server.put_calendar(calendar);
    }
    server
}

/// `calendar` as one the user isn't subscribed to.
fn turned_off(mut calendar: Value) -> Value {
    calendar["isSubscribed"] = json!(false);
    calendar
}

/// Someone as Stalwart has them, in its account `id`. The account goes by
/// their address, and so does their principal, which has their name as its
/// description. The Session lists calendars whatever they share.
fn on_stalwart(id: &str, address: &str, name: Option<&str>, shared: Option<Vec<Value>>) -> Someone {
    let principal = format!("p-{id}");
    Someone {
        account: json!({
            "name": address, "isPersonal": false, "isReadOnly": false,
            "accountCapabilities": {
                "urn:ietf:params:jmap:mail": {},
                CALENDARS: {"mayCreateCalendar": false},
                "urn:ietf:params:jmap:principals:owner": {
                    "accountIdForPrincipal": "mail-account", "principalId": principal
                }
            }
        }),
        principal: Some(json!({
            "id": principal, "type": "individual", "name": address, "description": name,
            "email": address, "capabilities": {
                CALENDARS: {"accountId": id, "calendarAddress": format!("mailto:{address}")}
            }
        })),
        calendars: shared.map(holding),
        ..Someone::default()
    }
}

/// Someone as Cyrus has them: their account goes by their login and tells
/// their address, and the principal it names isn't found.
fn on_cyrus(login: &str, address: &str, shared: Vec<Value>) -> Someone {
    let mut someone = on_stalwart(login, address, None, Some(shared));
    someone.account["name"] = json!(login);
    someone.account["accountCapabilities"][PRINCIPALS] = json!({
        "currentUserPrincipalId": null,
        CALENDARS: {"accountId": login, "calendarAddress": format!("mailto:{address}")}
    });
    someone.principal = None;
    someone
}

fn alice() -> Someone {
    let calendars = vec![
        writable_calendar("b", "Planning", 1),
        turned_off(jmap_calendar("c", "Drafts", 2)),
    ];
    on_stalwart("c", ALICE, Some("Alice Example"), Some(calendars))
}

/// A server that has the user's own calendar, Mine, with the event Dentist,
/// and what `people` share, each in their account.
fn sharing_with_me(people: Vec<(&str, Someone)>) -> (MockJmap, Sharing) {
    let (mut server, _) = calendars_server(
        vec![own_calendar("b", "Mine", 1)],
        vec![calendar_event("e-b", &["b"], "Dentist")],
    );
    let people = people
        .into_iter()
        .map(|(account, someone)| (account.to_owned(), someone))
        .collect();
    server.sharing = Arc::new(std::sync::Mutex::new(people));
    let sharing = server.sharing.clone();
    (server, sharing)
}

/// People who share a calendar of their name each.
fn everyone<'a>(names: &[&'a str]) -> Vec<(&'a str, Someone)> {
    let someone = |name: &'a str| {
        let calendars = vec![jmap_calendar("b", name, 1)];
        let address = format!("{name}@example.test");
        (name, on_stalwart(name, &address, None, Some(calendars)))
    };
    names.iter().copied().map(someone).collect()
}

/// Follows what others share, as a pass of mail does once it kept the
/// account's own calendars.
async fn follow(ctx: &SyncCtx, mock: &Mock, asked: &mut Option<Asked>) {
    calendars::offer_others(ctx, 1, &mock.connected, asked).await;
}

async fn others(ctx: &SyncCtx, account_id: i64) -> Vec<JmapConnection> {
    ctx.calendar_db
        .read(move |conn| repo::jmap_calendars::others(conn, account_id))
        .await
        .unwrap()
}

/// Whose calendars sync beside the user's own, by their names, each with
/// their address and the account that holds them.
async fn people(ctx: &SyncCtx) -> Vec<(String, Option<String>, String)> {
    others(ctx, 1)
        .await
        .into_iter()
        .map(|theirs| {
            let owner = theirs.owner.unwrap();
            (owner.name, owner.address, theirs.remote_account_id)
        })
        .collect()
}

fn person(name: &str, address: &str, account: &str) -> (String, Option<String>, String) {
    (name.into(), Some(address.into()), account.into())
}

/// Syncs what everyone shares, with the changes made here, as the account's
/// calendar task does.
async fn sync_others(ctx: &SyncCtx, mock: &Mock) {
    let mut routes = ctx
        .calendar_db
        .read(|conn| {
            let own = repo::sender_identities::OwnAddresses::default();
            crate::caldav::route::pending(conn, 1, &[], &own)
        })
        .await
        .unwrap();
    for theirs in others(ctx, 1).await {
        let place = Place::theirs(&mock.connected, &theirs.remote_account_id).unwrap();
        let pushes = routes.pushes.remove(&theirs.id).unwrap_or_default();
        let (db, bus) = (&ctx.calendar_db, &ctx.bus);
        calendars::sync(db, bus, &place, theirs.id, &pushes, "me@test.dev")
            .await
            .unwrap();
    }
}

/// The calls of `method` for `account`.
fn asked_for(mock: &Mock, method: &str, account: &str) -> usize {
    mock.calls(method)
        .iter()
        .filter(|call| call["accountId"] == account)
        .count()
}

/// Everyone who has a calendar the user subscribed to shows with it, and
/// under their name.
#[tokio::test]
async fn what_others_share_syncs_beside_the_users_own() {
    let (_dir, ctx, _) = fixture().await;
    let holidays = jmap_calendar("Default", "Holidays", 1);
    let travel = turned_off(jmap_calendar("b", "Travel", 1));
    let mut mine_too = on_stalwart("f", "me@old.test", None, Some(vec![travel.clone()]));
    mine_too.account["isPersonal"] = json!(true);
    let (server, _) = sharing_with_me(vec![
        ("c", alice()),
        (
            "user2",
            on_cyrus("user2", "bob@example.test", vec![holidays]),
        ),
        // Nothing of hers is turned on, and he shares his mail alone.
        (
            "d",
            on_stalwart("d", "carol@example.test", Some("Carol"), Some(vec![travel])),
        ),
        ("e", on_stalwart("e", "dan@example.test", None, None)),
        // Another account of the user's own.
        ("f", mine_too),
    ]);
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    let mut told = ctx.bus.subscribe();
    let mut answered = None;
    follow(&ctx, &mock, &mut answered).await;
    assert_eq!(
        people(&ctx).await,
        [
            person("Alice Example", ALICE, "c"),
            person("user2", "bob@example.test", "user2"),
        ]
    );
    assert!(matches!(
        told.try_recv(),
        Ok(CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    // One question to everyone, and one of who they are for those it is for.
    let asked = mock.calls("Calendar/get");
    let accounts = asked.iter().map(|call| &call["accountId"]);
    assert_eq!(accounts.collect::<Vec<_>>(), ["c", "d", "e", "user2"]);
    assert_eq!(mock.calls("request").len(), 3);
    let principals = mock.calls("Principal/get");
    assert_eq!(principals.len(), 1);
    assert_eq!(principals[0]["ids"], json!(["p-c", "p-user2"]));
    // All of them could say, which holds for hours.
    let hour = Duration::from_secs(60 * 60);
    assert!(answered.unwrap().again > std::time::Instant::now() + hour);

    // Their ids are the same as the user's own, and so is the event's UID.
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    let everything = showing(&[
        ("Dentist", "Mine"),
        ("In Holidays", "Holidays"),
        ("In Planning", "Planning"),
    ]);
    assert_eq!(shown_events(&ctx).await, everything);
    let owners = ctx
        .calendar_db
        .read(|conn| repo::caldav::list_calendars(conn, Some(1)))
        .await
        .unwrap()
        .into_iter()
        .map(|calendar| {
            let owner = calendar.owner.map(|owner| owner.name);
            (calendar.display_name.unwrap(), owner, calendar.shared_in)
        })
        .collect::<std::collections::BTreeSet<_>>();
    let calendar = |name: &str, owner: Option<&str>| {
        (name.to_owned(), owner.map(str::to_owned), owner.is_some())
    };
    let expected = [
        calendar("Holidays", Some("user2")),
        calendar("Mine", None),
        calendar("Planning", Some("Alice Example")),
    ];
    assert_eq!(owners.into_iter().collect::<Vec<_>>(), expected);
    mock.task.abort();
}

/// The account's calendar task syncs everyone's calendars in the session of
/// its own, and says nothing of someone who stopped sharing theirs.
#[tokio::test]
async fn one_sign_in_syncs_everyones_calendars() {
    let (_dir, ctx, _) = fixture().await;
    let holidays = jmap_calendar("Default", "Holidays", 1);
    let bob = on_cyrus("user2", "bob@example.test", vec![holidays]);
    let (server, sharing) = sharing_with_me(vec![("c", alice()), ("user2", bob)]);
    let mock = server.start().await;
    signed_in(&ctx, &mock).await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    let sessions = || mock.calls("session").len();
    let before = sessions();
    opened(&mock, client::SessionAccount::Own(None)).await;
    let one_sign_in = sessions() - before;

    ctx.calendars.start(1).await;
    let task = ctx.calendars.handle(1).await.unwrap();
    let before = sessions();
    task.sync_now().await;
    assert_eq!(sessions() - before, one_sign_in);
    let own = ("Dentist", "Mine");
    let (holidays, planning) = (("In Holidays", "Holidays"), ("In Planning", "Planning"));
    let everything = showing(&[own, holidays, planning]);
    assert_eq!(shown_events(&ctx).await, everything);
    // It asked whom the server schedules for with each of them, too.
    let schedules_for = ctx
        .calendar_db
        .read(|conn| {
            let mut addresses = Vec::new();
            for theirs in repo::jmap_calendars::others(conn, 1)? {
                let (scheduling, _) = repo::caldav::scheduling(conn, theirs.id)?.unwrap();
                assert!(scheduling.auto_schedule);
                addresses.push(scheduling.addresses);
            }
            Ok(addresses)
        })
        .await
        .unwrap();
    assert_eq!(schedules_for, [[ALICE], ["bob@example.test"]]);

    // Their calendars leave with the next pass of mail, not before. Either
    // the Session no longer lists them, or it does and nothing is shared.
    let changed = |calendars: &mut MockCalendars| {
        let event = calendar_event("e-b", &["b"], "In Planning, later");
        calendars.put_event(event);
    };
    for gone in [false, true] {
        {
            let mut sharing = sharing.lock().unwrap();
            if gone {
                sharing.remove("user2");
            } else {
                sharing.get_mut("user2").unwrap().calendars = None;
            }
            changed(sharing.get_mut("c").unwrap().calendars.as_mut().unwrap());
        }
        task.sync_now().await;
        let planning = ("In Planning, later", "Planning");
        let everything = showing(&[own, holidays, planning]);
        assert_eq!(shown_events(&ctx).await, everything);
        let connections = ctx
            .calendar_db
            .read(|conn| repo::caldav::list_connections(conn))
            .await
            .unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].last_error, None);
    }
    // What goes wrong with someone's calendars shows with the account's.
    sharing.lock().unwrap().get_mut("c").unwrap().down = true;
    task.sync_now().await;
    let connections = ctx
        .calendar_db
        .read(|conn| repo::caldav::list_connections(conn))
        .await
        .unwrap();
    assert!(connections[0].last_error.is_some());
    ctx.calendars.stop(1).await;
    mock.task.abort();
}

/// Has the account's calendar task sign in to the mock's server.
async fn signed_in(ctx: &SyncCtx, mock: &Mock) {
    persist_session(ctx, 1, &mock.connected).await.unwrap();
    let password = "example-password".to_owned();
    credentials::store_async(ctx.credentials.clone(), 1, Slot::Password, password)
        .await
        .unwrap();
}

/// A server takes only so many requests of a user at once, so however many
/// people share calendars, the account's calendar task asks one thing after
/// another. Once the server asks to wait, everyone does.
#[tokio::test]
async fn everyones_calendars_sync_one_after_another() {
    let (_dir, ctx, _) = fixture().await;
    let people = everyone(&["Ann", "Ben", "Cleo", "Dora", "Eli", "Fay"]);
    let (mut server, _) = sharing_with_me(people);
    server.delay = Some(|_, _| Some(Duration::from_millis(5)));
    let at_once = server.at_once.clone();
    at_once.store(1, Ordering::SeqCst);
    let mock = server.start().await;
    signed_in(&ctx, &mock).await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    ctx.calendars.start(1).await;
    let task = ctx.calendars.handle(1).await.unwrap();
    let mut told = ctx.bus.subscribe();
    task.sync_now().await;
    let refused = || mock.calls("refused request").len();
    assert_eq!(refused(), 0);
    let everything = showing(&[
        ("Dentist", "Mine"),
        ("In Ann", "Ann"),
        ("In Ben", "Ben"),
        ("In Cleo", "Cleo"),
        ("In Dora", "Dora"),
        ("In Eli", "Eli"),
        ("In Fay", "Fay"),
    ]);
    assert_eq!(shown_events(&ctx).await, everything);
    // Each shows once it came, not with the last one.
    let mut updates = 0;
    while let Ok(event) = told.try_recv() {
        updates += usize::from(matches!(event, CoreEvent::CalendarUpdated { .. }));
    }
    assert_eq!(updates, 7);

    at_once.store(0, Ordering::SeqCst);
    task.sync_now().await;
    assert_eq!(refused(), 1);
    assert_eq!(shown_events(&ctx).await, everything);
    ctx.calendars.stop(1).await;
    mock.task.abort();
}

/// The account's own calendars are on the same server as everyone's, so
/// whoever's it is that has the server ask to wait, all of them do.
#[tokio::test]
async fn a_server_that_asks_to_wait_is_left_alone_for_everyone() {
    // As it is asked for their addresses first, or for their events later.
    for at_first in [true, false] {
        let (_dir, ctx, _) = fixture().await;
        let (server, sharing) = sharing_with_me(everyone(&["Ann", "Ben", "Cleo"]));
        let mine = server.calendars.clone().unwrap();
        let mock = server.start().await;
        signed_in(&ctx, &mock).await;
        calendars_offered(&ctx, &mock).await;
        follow(&ctx, &mock, &mut None).await;
        ctx.calendars.start(1).await;
        let task = ctx.calendars.handle(1).await.unwrap();
        let mut shown = Vec::new();
        if !at_first {
            task.sync_now().await;
            let (ben, cleo) = (("In Ben", "Ben"), ("In Cleo", "Cleo"));
            let before = [("Dentist", "Mine"), ("In Ann", "Ann"), ben, cleo];
            assert_eq!(shown_events(&ctx).await, showing(&before));
            shown = vec![("Later", "Ann"), ("Later", "Mine"), ben, cleo];
        }
        let later = |calendars: &mut MockCalendars| {
            calendars.put_event(calendar_event("e-b", &["b"], "Later"));
        };
        later(&mut mine.lock().unwrap());
        {
            let mut sharing = sharing.lock().unwrap();
            sharing.get_mut("Ben").unwrap().limited = true;
            for someone in sharing.values_mut() {
                later(someone.calendars.as_mut().unwrap());
            }
        }
        let refused = || mock.calls("refused request").len();
        task.sync_now().await;
        assert_eq!(refused(), 1, "{at_first}");
        shown.sort();
        assert_eq!(shown_events(&ctx).await, showing(&shown), "{at_first}");

        // Someone who asks again at once doesn't have it asked again yet.
        let asked = || (mock.calls("session").len(), mock.calls("request").len());
        let before = asked();
        task.sync_now().await;
        assert_eq!((asked(), refused()), (before, 1), "{at_first}");
        ctx.calendars.stop(1).await;
        mock.task.abort();
    }
}

/// So do the rest once two in a row don't reach the server, also when it was
/// there for those before them. The next sync has them first, so that no one
/// waits for good behind two whom the server never answers for.
#[tokio::test]
async fn a_server_out_of_reach_is_left_alone_for_everyone() {
    let (_dir, ctx, _) = fixture().await;
    let people = everyone(&["Ann", "Ben", "Cleo", "Dora", "Eli"]);
    let (server, sharing) = sharing_with_me(people);
    let mock = server.start().await;
    signed_in(&ctx, &mock).await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    ctx.calendars.start(1).await;
    let task = ctx.calendars.handle(1).await.unwrap();
    task.sync_now().await;
    for someone in sharing.lock().unwrap().values_mut() {
        let calendars = someone.calendars.as_mut().unwrap();
        calendars.put_event(calendar_event("e-b", &["b"], "Later"));
    }
    let lose = |names: &[&str]| {
        for (name, someone) in sharing.lock().unwrap().iter_mut() {
            someone.lost = names.contains(&name.as_str());
        }
    };
    lose(&["Ann", "Cleo", "Dora"]);
    for eli in [("In Eli", "Eli"), ("Later", "Eli")] {
        task.sync_now().await;
        let mut shown = vec![
            ("Dentist", "Mine"),
            ("In Ann", "Ann"),
            ("In Cleo", "Cleo"),
            ("In Dora", "Dora"),
            ("Later", "Ben"),
            eli,
        ];
        shown.sort_unstable();
        assert_eq!(shown_events(&ctx).await, showing(&shown));
    }

    lose(&[]);
    task.sync_now().await;
    let mut shown = vec![("Dentist", "Mine")];
    shown.extend(["Ann", "Ben", "Cleo", "Dora", "Eli"].map(|name| ("Later", name)));
    assert_eq!(shown_events(&ctx).await, showing(&shown));
    ctx.calendars.stop(1).await;
    mock.task.abort();
}

/// Turns Alice's calendar on or off for the user, as from another device.
fn turn(sharing: &Sharing, on: bool) {
    let mut sharing = sharing.lock().unwrap();
    let calendars = sharing.get_mut("c").unwrap().calendars.as_mut().unwrap();
    let mut calendar = writable_calendar("b", "Planning", 1);
    calendar["isSubscribed"] = json!(on);
    calendars.put_calendar(calendar);
}

/// Everyone is asked once in a session, unless something changed. No server
/// tells of a calendar turned on or off on another device.
#[tokio::test]
async fn others_are_asked_again_now_and_then() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let state = server.session_state.clone();
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    let mut asked = None;
    let times = || asked_for(&mock, "Calendar/get", "c");
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!(people(&ctx).await.len(), 1);
    let mut told = ctx.bus.subscribe();
    turn(&sharing, false);
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!((times(), people(&ctx).await.len()), (1, 1));

    // Hours later.
    let now = std::time::Instant::now();
    let again = &mut asked.as_mut().unwrap().again;
    assert!(*again > now + Duration::from_secs(3600));
    *again = now;
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!((times(), people(&ctx).await.len()), (2, 0));
    assert!(told.try_recv().is_ok());

    // Another Session, which any answer tells of.
    turn(&sharing, true);
    *state.lock().unwrap() = "session-1";
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!((times(), people(&ctx).await.len()), (2, 0));
    calendar_sync(&ctx, &mock, own).await;
    assert!(mock.connected.session_changed());
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!((times(), people(&ctx).await.len()), (3, 1));
    assert!(told.try_recv().is_ok());
    // One that changes nothing tells nothing.
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!((times(), people(&ctx).await.len()), (4, 1));
    assert!(told.try_recv().is_err());
    mock.task.abort();
}

/// A server in trouble takes nothing away, and is asked again soon.
#[tokio::test]
async fn whoever_the_server_cant_say_anything_of_stays() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let down = server.data_down.clone();
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    let theirs = others(&ctx, 1).await;
    assert_eq!(theirs.len(), 1);

    let mut bob = on_cyrus(
        "user2",
        "bob@example.test",
        vec![jmap_calendar("b", "B", 1)],
    );
    bob.down = true;
    {
        let mut sharing = sharing.lock().unwrap();
        sharing.insert("user2".into(), bob);
        sharing.get_mut("c").unwrap().down = true;
    }
    let own = client::SessionAccount::Own(None);
    let mock = Mock {
        connected: opened(&mock, own).await,
        ..mock
    };
    let soon = std::time::Instant::now() + Duration::from_secs(600);
    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!(others(&ctx, 1).await, theirs);
    assert!(asked.unwrap().again < soon);

    // They answer again, and who they are doesn't come. A name known already
    // stays, and a new one is what the session has.
    for someone in sharing.lock().unwrap().values_mut() {
        someone.down = false;
    }
    down.store(true, Ordering::SeqCst);
    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    let both = [
        person("Alice Example", ALICE, "c"),
        person("user2", "bob@example.test", "user2"),
    ];
    assert_eq!(people(&ctx).await, both);
    assert!(asked.unwrap().again < soon);
    mock.task.abort();
}

/// What people are called: the name their server has for them, wherever it
/// has it, before their address or their login. Their address is the one it
/// sends invitations from, if it does for them.
#[tokio::test]
async fn people_go_by_the_names_their_server_has() {
    let calendars = || Some(vec![jmap_calendar("b", "B", 1)]);
    let named = |name: Value, description: Value, email: Value| {
        let mut someone = on_stalwart("c", "session name", None, calendars());
        let principal = someone.principal.as_mut().unwrap();
        principal["name"] = name;
        principal["description"] = description;
        principal["email"] = email;
        principal["capabilities"][CALENDARS]["calendarAddress"] = json!(format!("mailto:{ALICE}"));
        someone
    };
    let sends_nothing = |mut someone: Someone| {
        let principal = someone.principal.as_mut().unwrap();
        principal["capabilities"][CALENDARS]["calendarAddress"] = Value::Null;
        someone
    };
    let mut addressed = sends_nothing(named(json!(""), Value::Null, json!(ALICE)));
    addressed.account["name"] = json!("");
    let mut nameless = on_stalwart("c", "", None, calendars());
    nameless.principal = None;
    let office = json!("office@example.test");
    for (someone, name, address) in [
        // As RFC 9670 has it.
        (
            named(json!("Jane  Doe"), json!("In charge"), office.clone()),
            "Jane Doe",
            Some(ALICE),
        ),
        // As Stalwart has it, with a name or without one.
        (
            named(json!(ALICE), json!("Alice"), json!(ALICE)),
            "Alice",
            Some(ALICE),
        ),
        (
            named(json!(ALICE), Value::Null, json!(ALICE)),
            "session name",
            Some(ALICE),
        ),
        (
            sends_nothing(named(json!(""), json!(" "), office)),
            "session name",
            None,
        ),
        (addressed, ALICE, None),
        // At least the account has an id.
        (nameless, "c", None),
    ] {
        let (_dir, ctx, _) = fixture().await;
        let (server, _) = sharing_with_me(vec![("c", someone)]);
        let mock = server.start().await;
        calendars_offered(&ctx, &mock).await;
        follow(&ctx, &mock, &mut None).await;
        let owner = CalendarOwner {
            name: name.into(),
            address: address.map(str::to_owned),
        };
        let theirs = others(&ctx, 1).await.remove(0);
        assert_eq!(theirs.owner, Some(owner));
        mock.task.abort();
    }
}

/// What someone stops sharing leaves this device with the next pass of mail,
/// which hears of it. What the user changed there and couldn't go up stays,
/// on this device alone, as a conflict copy when their own calendar has the
/// event too.
#[tokio::test]
async fn what_others_stop_sharing_leaves() {
    let (_dir, ctx, _) = fixture().await;
    let mut alice = alice();
    let review = calendar_event("e-r", &["b"], "Review");
    alice.calendars.as_mut().unwrap().put_event(review);
    let (server, sharing) = sharing_with_me(vec![("c", alice)]);
    let state = server.session_state.clone();
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    // Dentist and In Planning have the same UID, as one meeting does.
    let hers = [("In Planning", "Planning"), ("Review", "Planning")];
    let everything = showing(&[("Dentist", "Mine"), hers[0], hers[1]]);
    assert_eq!(shown_events(&ctx).await, everything);
    retitle(&ctx, "In Planning", "Planning, moved").await;
    retitle(&ctx, "Review", "Review, moved").await;

    sharing.lock().unwrap().remove("c");
    *state.lock().unwrap() = "session-1";
    calendar_sync(&ctx, &mock, own).await;
    follow(&ctx, &mock, &mut asked).await;
    assert!(others(&ctx, 1).await.is_empty());
    assert_eq!(shown_events(&ctx).await, showing(&[("Dentist", "Mine")]));
    let kept = ctx
        .calendar_db
        .read(|conn| {
            let titles = conn
                .prepare(
                    "SELECT summary FROM calendar_events
                     WHERE calendar_id IS NULL AND account_id = 0 AND dirty = 0
                     ORDER BY summary",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(titles)
        })
        .await
        .unwrap();
    assert_eq!(kept, ["Planning, moved (conflict copy)", "Review, moved"]);
    mock.task.abort();
}

/// A calendar turned on here while the server is being asked stays, though
/// the answer is from before that: the first one of someone's, and one more
/// when their others were turned off on another device.
#[tokio::test]
async fn what_is_turned_on_meanwhile_stays() {
    for shows_already in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let (mut server, sharing) = sharing_with_me(vec![("c", alice())]);
        // The pass of mail reads less of them than the account's settings.
        server.delay = Some(|method, arguments| {
            let asks = method == "Calendar/get" && arguments["properties"].is_array();
            asks.then_some(Duration::from_millis(500))
        });
        let mock = server.start().await;
        calendars_offered(&ctx, &mock).await;
        let mut asked = None;
        if shows_already {
            follow(&ctx, &mock, &mut asked).await;
            asked.as_mut().unwrap().again = std::time::Instant::now();
        }
        turn(&sharing, false);
        let before = asked_for(&mock, "Calendar/get", "c");
        let turned_on = async {
            while asked_for(&mock, "Calendar/get", "c") == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let drafts = CalendarChange::Subscribe {
                id: "c".into(),
                subscribed: true,
            };
            let changed = change_calendars_of(&ctx, &mock, Some("c"), drafts).await;
            changed.unwrap().0
        };
        let (_, came) = tokio::join!(follow(&ctx, &mock, &mut asked), turned_on);
        assert_eq!(came, !shows_already);
        assert_eq!(others(&ctx, 1).await.len(), 1);
        assert!(asked.is_none(), "it asks again with the next pass");
        follow(&ctx, &mock, &mut asked).await;
        assert_eq!(others(&ctx, 1).await.len(), 1);
        assert!(asked.is_some());
        mock.task.abort();
    }
}

/// Has the account 1 open `account` on the server, or none.
async fn open_mailbox(ctx: &SyncCtx, account: Option<&'static str>) {
    ctx.db
        .write(move |conn| {
            let open = "UPDATE accounts SET jmap_account_id = ?1 WHERE id = 1";
            conn.execute(open, [account])?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Someone whose mailbox opens here, or who has an account here, has their
/// calendars there: they move from the account they share them with in one
/// step, and come back to it once theirs is gone.
#[tokio::test]
async fn an_account_that_opens_takes_its_calendars_along() {
    for shared in [true, false] {
        let (_dir, ctx, _) = if shared {
            mailbox_fixture().await
        } else {
            two_accounts().await
        };
        let _nudges = ctx.calendars.watch(2).await;
        let (server, _) = sharing_with_me(vec![("c", alice())]);
        let mock = server.start().await;
        let offer_others = async |asked: &mut Option<Asked>| {
            calendars::offer_others(&ctx, 2, &mock.connected, asked).await;
            others(&ctx, 2).await.len()
        };
        calendars::offer(&ctx, 2, &mock.connected, &mut None).await;
        let mut asked = None;
        assert_eq!(offer_others(&mut asked).await, 1);

        // Its calendars show where they are until the mailbox has them.
        open_mailbox(&ctx, Some("c")).await;
        assert_eq!(offer_others(&mut asked).await, 1);
        let theirs = opened(&mock, client::SessionAccount::Shared("c")).await;
        let their_task = ctx.calendars.watch(1).await;
        let mut told = ctx.bus.subscribe();
        calendars::offer(&ctx, 1, &theirs, &mut None).await;
        assert!(others(&ctx, 2).await.is_empty(), "shared {shared}");
        let connection = jmap_connection(&ctx).await.unwrap();
        assert_eq!(connection.remote_account_id, "c");
        assert_eq!(connection.owner, None);
        assert!(told.try_recv().is_ok());
        // A mailbox has none of what others share with whoever opens it.
        calendars::offer_others(&ctx, 1, &theirs, &mut None).await;
        assert!(others(&ctx, 1).await.is_empty());

        // They stay there, also while a CalDAV server syncs them.
        let times = || asked_for(&mock, "Calendar/get", "c");
        let before = times();
        assert_eq!(offer_others(&mut asked).await, 0);
        ctx.calendar_db
            .write(|conn| repo::jmap_calendars::give_way(conn, 1))
            .await
            .unwrap();
        assert_eq!(offer_others(&mut asked).await, 0);
        assert_eq!(offer_others(&mut None).await, 0);
        assert_eq!(times(), before, "shared {shared}");

        // Then it closes, and opens again before anyone else has them.
        ctx.calendar_db
            .write(|conn| repo::jmap_calendars::withdraw(conn, 1))
            .await
            .unwrap();
        if shared {
            assert_eq!(offer_others(&mut asked).await, 0, "it brings them itself");
        }
        open_mailbox(&ctx, None).await;
        assert_eq!(offer_others(&mut asked).await, 1);
        calendars::offer(&ctx, 1, &theirs, &mut None).await;
        assert!(others(&ctx, 2).await.is_empty());
        assert!(jmap_connection(&ctx).await.is_some());
        drop(their_task);
        mock.task.abort();
    }
}

/// So does someone whom a CalDAV server on the same site is signed in to as.
#[tokio::test]
async fn who_a_caldav_server_here_signs_in_as_has_them_there() {
    let (_dir, ctx, _) = fixture().await;
    let holidays = jmap_calendar("Default", "Holidays", 1);
    let bob = on_cyrus("user2", "bob@example.test", vec![holidays]);
    let (server, _) = sharing_with_me(vec![("c", alice()), ("user2", bob)]);
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    let mut asked = None;
    let mut shared = async || {
        follow(&ctx, &mock, &mut asked).await;
        let people = people(&ctx).await.into_iter();
        people.map(|(_, _, account)| account).collect::<Vec<_>>()
    };
    assert_eq!(shared().await, ["c", "user2"]);
    let here = format!("{}/dav/", mock.connected.base_url);
    let elsewhere = "https://dav.elsewhere.test/";
    for (url, user, left) in [
        (here.as_str(), "Alice@example.test", &["user2"][..]),
        (&here, "user2", &["c"]),
        (&here, "bob@example.test", &["c"]),
        (&here, "carol@example.test", &["c", "user2"]),
        (&here, "", &["c", "user2"]),
        (elsewhere, ALICE, &["c", "user2"]),
    ] {
        let caldav = caldav_connection(&ctx, url, user).await;
        assert_eq!(shared().await, left, "{user} at {url}");
        let listed = managed_calendars(&ctx, &mock).await.others.into_iter();
        let listed: Vec<_> = listed.map(|theirs| theirs.remote_account_id).collect();
        assert_eq!(listed, left, "{user} at {url}");
        ctx.calendar_db
            .write(move |conn| repo::caldav::remove_connection(conn, caldav))
            .await
            .unwrap();
        assert_eq!(shared().await, ["c", "user2"]);
    }
    // One calendar's own address brings none of the others.
    caldav_connection(&ctx, &here, "user2").await;
    ctx.calendar_db
        .write(|conn| {
            conn.execute("UPDATE calendar_connections SET principal_url = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(shared().await, ["c", "user2"]);
    mock.task.abort();
}

/// A CalDAV server that syncs the account's own calendars lists those of
/// others among them, so none of either sync over JMAP.
#[tokio::test]
async fn others_calendars_wait_with_the_accounts_own_for_caldav() {
    let (_dir, ctx, _) = fixture().await;
    let (server, _) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!(others(&ctx, 1).await.len(), 1);
    let base_url = format!("{}/dav/", mock.connected.base_url);
    for passes_meanwhile in [false, true] {
        let caldav = caldav_connection(&ctx, &base_url, "me").await;
        offer_calendars(&ctx, &mock, &mut None).await;
        assert!(jmap_connection(&ctx).await.is_none());
        assert!(others(&ctx, 1).await.is_empty());
        if passes_meanwhile {
            let before = asked_for(&mock, "Calendar/get", "c");
            follow(&ctx, &mock, &mut asked).await;
            assert!(others(&ctx, 1).await.is_empty() && asked.is_none());
            assert_eq!(asked_for(&mock, "Calendar/get", "c"), before);
        }
        // They come back with the account's own once it is gone.
        ctx.calendar_db
            .write(move |conn| repo::caldav::remove_connection(conn, caldav))
            .await
            .unwrap();
        calendars_offered(&ctx, &mock).await;
        follow(&ctx, &mock, &mut asked).await;
        assert_eq!(others(&ctx, 1).await.len(), 1);
    }
    mock.task.abort();
}

/// Switches the calendars of `account_id` to the mock's server from a CalDAV
/// server on its site, which lists those of others, `theirs`, among the
/// user's own, Mine: each by where it is, its name and whether it shows.
/// All have the same meeting. Returns the account's JMAP connection.
async fn switched_from_caldav(
    ctx: &SyncCtx,
    mock: &Mock,
    account_id: i64,
    theirs: &'static [(&'static str, &'static str, bool)],
) -> i64 {
    let base_url = mock.connected.base_url.clone();
    ctx.calendar_db
        .write(move |conn| {
            let mut connection = repo::caldav::ConnectionConfig {
                id: 0,
                account_id,
                kind: CalendarConnectionKind::Generic,
                base_url: format!("{base_url}/dav/cal/"),
                username: "me".into(),
                principal_url: None,
                home_set_url: None,
                enabled: true,
                last_error: None,
            };
            connection.id = repo::caldav::insert_connection(conn, &connection)?;
            let mine = ("me%40test.dev/default", "Mine", true);
            for (path, name, shows) in theirs.iter().copied().chain([mine]) {
                let own = name == "Mine";
                let url = format!("{}{path}/", connection.base_url);
                let calendar = repo::caldav::upsert_calendar_with_initial_enabled(
                    conn,
                    &connection,
                    &url,
                    Some(name),
                    Some("#abcdef"),
                    false,
                    shows,
                )?;
                repo::caldav::set_calendar_color(conn, calendar, "#123456", true)?;
                let rights = Rights {
                    writable: Some(true),
                    removes: Some(true),
                    shared_in: Some(!own),
                };
                repo::caldav::set_calendar_rights(conn, calendar, rights)?;
                let title = if own { "Dentist" } else { "Theirs" };
                let ics = caldav_copy("e-b@calendar.example", title);
                let event = crate::calendar::parse_ics(&ics).remove(0);
                let href = format!("{url}e-b.ics");
                repo::calendar::upsert_remote(
                    conn, account_id, calendar, &href, "\"1\"", &ics, &event,
                )?;
            }
            repo::jmap_calendars::stand_by(conn, account_id, &base_url, "mail-account")?;
            let offer = repo::jmap_calendars::offer_of(conn, account_id)?.unwrap();
            let tx = conn.transaction()?;
            let own = calendars::take_over(&tx, &offer, &[connection])?;
            tx.commit()?;
            Ok(own)
        })
        .await
        .unwrap()
}

/// What a test had the user subscribe to in `account`, once for each time.
fn turned_on(mock: &Mock, account: &str) -> Vec<Value> {
    mock.calls("Calendar/set")
        .into_iter()
        .filter(|call| call["accountId"] == account)
        .map(|call| call["update"].clone())
        .collect()
}

/// A CalDAV server lists others' calendars among the user's. Those that
/// showed are turned on once the user switches, and look as they did.
#[tokio::test]
async fn others_calendars_come_along_from_caldav() {
    let (_dir, ctx, _) = fixture().await;
    let off = |name: &str| Some(vec![turned_off(jmap_calendar("b", name, 1))]);
    let holidays = jmap_calendar("Default", "Holidays", 1);
    let mut carol = on_stalwart("d", "carol@example.test", Some("Carol"), off("Travel"));
    carol.down = true;
    let mut dan = on_stalwart("e", "dan@example.test", None, off("Garden"));
    dan.calendars.as_mut().unwrap().refuse_calendars = Some(json!({"type": "forbidden"}));
    let (server, sharing) = sharing_with_me(vec![
        ("c", alice()),
        ("d", carol),
        ("e", dan),
        (
            "user2",
            on_cyrus("user2", "bob@example.test", vec![holidays]),
        ),
    ]);
    turn(&sharing, false);
    let mock = server.start().await;
    let theirs = &[
        ("alice%40example.test/planning", "Planning", true),
        ("alice%40example.test/drafts", "Drafts", false),
        ("carol%40example.test/default", "Travel", true),
        ("dan%40example.test/default", "Garden", true),
        ("me/user2.Default", "Holidays", false),
        // Shared no longer.
        ("erin%40example.test/default", "Erin", true),
    ];
    let own = switched_from_caldav(&ctx, &mock, 1, theirs).await;
    // The user's own event waits for its server's, and not a copy of it in
    // someone else's calendar.
    let dentist = event_id(&ctx, "Dentist").await;
    assert_eq!(events_here(&ctx).await.len(), 1);

    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    let on = [json!({"b": {"isSubscribed": true}})];
    assert_eq!(turned_on(&mock, "c"), on);
    assert_eq!(turned_on(&mock, "e"), on);
    assert_eq!(mock.calls("Calendar/set").len(), 2);
    let alice = person("Alice Example", ALICE, "c");
    let bob = person("user2", "bob@example.test", "user2");
    assert_eq!(people(&ctx).await, [alice, bob.clone()]);
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    assert_eq!(event_id(&ctx, "Dentist").await, dentist);
    let looks = ctx
        .calendar_db
        .read(|conn| repo::caldav::list_calendars(conn, Some(1)))
        .await
        .unwrap()
        .into_iter()
        .map(|calendar| {
            let name = calendar.display_name.unwrap();
            (name, calendar.color.unwrap(), calendar.enabled)
        })
        .collect::<Vec<_>>();
    let look = |name: &str, shows| (name.to_owned(), "#123456".to_owned(), shows);
    let expected = [
        look("Mine", true),
        look("Planning", true),
        look("Holidays", false),
    ];
    assert_eq!(looks, expected);
    let everything = showing(&[("Dentist", "Mine"), ("In Planning", "Planning")]);
    assert_eq!(shown_events(&ctx).await, everything);

    // Whoever's account couldn't answer is asked again soon. What the user
    // turned off meanwhile stays off, and what was refused is theirs to try.
    let soon = std::time::Instant::now() + Duration::from_secs(600);
    assert!(asked.as_ref().unwrap().again < soon);
    turn(&sharing, false);
    sharing.lock().unwrap().get_mut("d").unwrap().down = false;
    asked.as_mut().unwrap().again = std::time::Instant::now();
    follow(&ctx, &mock, &mut asked).await;
    assert_eq!(turned_on(&mock, "d"), on);
    assert_eq!(mock.calls("Calendar/set").len(), 3);
    let carol = person("Carol", "carol@example.test", "d");
    assert_eq!(people(&ctx).await, [carol, bob]);
    assert!(asked.unwrap().again > soon);
    mock.task.abort();
}

/// Once the user turned one of those on or off here, how it was before the
/// switch no longer counts, whenever its account answers again. A mailbox has
/// its calendars in a list of its own.
#[tokio::test]
async fn a_change_here_ends_what_a_switch_left() {
    for in_mailbox in [false, true] {
        let (_dir, ctx, _) = if in_mailbox {
            mailbox_fixture().await
        } else {
            fixture().await
        };
        let switched = if in_mailbox { 2 } else { 1 };
        open_mailbox(&ctx, in_mailbox.then_some("c")).await;
        let mut alice = alice();
        alice.down = true;
        let (server, sharing) = sharing_with_me(vec![("c", alice)]);
        turn(&sharing, false);
        let mock = server.start().await;
        let theirs = &[
            ("alice%40example.test/planning", "Planning", true),
            ("alice%40example.test/drafts", "Drafts", true),
        ];
        switched_from_caldav(&ctx, &mock, switched, theirs).await;
        let mut asked = None;
        calendars::offer_others(&ctx, switched, &mock.connected, &mut asked).await;
        let left = async || {
            let left = ctx
                .calendar_db
                .read(move |conn| repo::jmap_calendars::others_carried(conn, switched))
                .await
                .unwrap();
            left.into_iter().map(|left| left.name).collect::<Vec<_>>()
        };
        assert_eq!(left().await, ["Drafts", "Planning"]);
        sharing.lock().unwrap().get_mut("c").unwrap().down = false;
        for subscribed in [true, false] {
            let planning = CalendarChange::Subscribe {
                id: "b".into(),
                subscribed,
            };
            if in_mailbox {
                let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
                let (db, calendar_db) = (&ctx.db, &ctx.calendar_db);
                calendars::Listing::changed(db, calendar_db, 1, &mailbox, None, planning)
                    .await
                    .unwrap();
            } else {
                let changed = change_calendars_of(&ctx, &mock, Some("c"), planning).await;
                assert!(changed.unwrap().0);
            }
            assert_eq!(left().await, ["Drafts"]);
        }
        calendars::offer_others(&ctx, switched, &mock.connected, &mut asked).await;
        let on = |id: &str, on: bool| json!({id: {"isSubscribed": on}});
        let changes = [on("b", true), on("b", false), on("c", true)];
        assert_eq!(turned_on(&mock, "c"), changes);
        assert!(left().await.is_empty());
        mock.task.abort();
    }
}

/// So are those of someone whose mailbox opens here, which shows them then
/// as they were, whether it or the account that opens it is first to know.
#[tokio::test]
async fn a_mailboxs_calendars_come_along_from_caldav() {
    for mailbox_first in [false, true] {
        let (_dir, ctx, _) = mailbox_fixture().await;
        open_mailbox(&ctx, Some("c")).await;
        let (server, sharing) = sharing_with_me(vec![("c", alice())]);
        turn(&sharing, false);
        let mock = server.start().await;
        let theirs = &[
            ("alice%40example.test/planning", "Planning", true),
            ("alice%40example.test/drafts", "Drafts", false),
        ];
        switched_from_caldav(&ctx, &mock, 2, theirs).await;
        let mut mailbox_task = ctx.calendars.watch(1).await;
        let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
        let place = Place::of(&mailbox).unwrap();
        let mailbox_syncs = async || {
            calendars::offer(&ctx, 1, &mailbox, &mut None).await;
            let connection = jmap_connection(&ctx).await.unwrap().id;
            let (db, bus) = (&ctx.calendar_db, &ctx.bus);
            calendars::sync(db, bus, &place, connection, &[], "me@test.dev")
                .await
                .unwrap();
        };
        if mailbox_first {
            mailbox_syncs().await;
            while mailbox_task.try_recv().is_ok() {}
        }
        let mut asked = None;
        for _ in 0..2 {
            calendars::offer_others(&ctx, 2, &mock.connected, &mut asked).await;
            asked.as_mut().unwrap().again = std::time::Instant::now();
        }
        let on = json!({"b": {"isSubscribed": true}});
        assert_eq!(turned_on(&mock, "c"), [on]);
        assert!(others(&ctx, 2).await.is_empty());
        assert!(mailbox_task.try_recv().is_ok());
        mailbox_syncs().await;
        let looks = ctx
            .calendar_db
            .read(|conn| repo::caldav::list_calendars(conn, Some(1)))
            .await
            .unwrap()
            .into_iter()
            .map(|calendar| (calendar.display_name, calendar.color, calendar.enabled))
            .collect::<Vec<_>>();
        let planning = Some("Planning".to_owned());
        let color = Some("#123456".to_owned());
        assert_eq!(looks, [(planning, color, true)], "first {mailbox_first}");
        let shown = shown_events(&ctx).await;
        assert!(shown.contains(&("In Planning".to_owned(), "Planning".to_owned())));
        // From then on they are the mailbox's business.
        let asks = json!({
            "accountId": "c", "ids": null, "properties": ["id", "name", "isSubscribed"]
        });
        let asked = mock.calls("Calendar/get");
        assert_eq!(asked.iter().filter(|call| **call == asks).count(), 1);
        mock.task.abort();
    }
}

/// Pushes of the accounts whose calendars sync here wake the account's
/// calendar task, and those of their mail don't wake its worker.
#[tokio::test]
async fn pushes_of_others_calendars_reach_the_account() {
    let (_dir, ctx, _) = fixture().await;
    let travel = turned_off(jmap_calendar("b", "Travel", 1));
    let carol = on_stalwart("d", "carol@example.test", None, Some(vec![travel]));
    let (server, _) = sharing_with_me(vec![("c", alice()), ("d", carol)]);
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    let interest = Interest::of(&ctx, 1, &mock.connected).await;
    let changed = json!({"Mailbox": "s1", "CalendarEvent": "s1", "ContactCard": "s1"});
    for (account, mail, calendars) in [
        ("mail-account", true, true),
        ("c", false, true),
        ("d", false, false),
    ] {
        let pushed = Pushed::of(&push(json!({account: changed})), &interest);
        assert_eq!(
            [pushed.mail, pushed.contacts, pushed.calendars],
            [mail, false, calendars],
            "{account}"
        );
    }
    mock.task.abort();
}

/// What the user adds to someone's calendar, or changes there, goes to that
/// person's account.
#[tokio::test]
async fn what_the_user_writes_in_someones_calendar_goes_to_them() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    ctx.calendar_db
        .write(|conn| {
            let planning = conn.query_row(
                "SELECT id FROM calendars WHERE display_name = 'Planning'",
                [],
                |row| row.get(0),
            )?;
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(planning),
                "offsite@flectar-mail",
                "Offsite",
                None,
                None,
                None,
                None,
                "",
                &[],
                1_796_893_200_000,
                1_796_896_800_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)
        })
        .await
        .unwrap();
    retitle(&ctx, "In Planning", "In Planning, moved").await;
    calendar_upload(&ctx, &mock, own).await;
    assert_eq!(mock.calls("CalendarEvent/set").len(), 0);
    sync_others(&ctx, &mock).await;
    let sets = mock.calls("CalendarEvent/set");
    assert!(!sets.is_empty() && sets.iter().all(|call| call["accountId"] == "c"));
    let mut titles = {
        let sharing = sharing.lock().unwrap();
        let calendars = sharing["c"].calendars.as_ref().unwrap();
        let titles = calendars.events.iter().map(|event| event["title"].clone());
        titles.collect::<Vec<_>>()
    };
    titles.sort_by_key(|title| title.to_string());
    assert_eq!(titles, ["In Drafts", "In Planning, moved", "Offsite"]);
    let here = showing(&[
        ("Dentist", "Mine"),
        ("In Planning, moved", "Planning"),
        ("Offsite", "Planning"),
    ]);
    assert_eq!(shown_events(&ctx).await, here);
    mock.task.abort();
}

/// An answer to a date that was taken out of someone's series asks the account
/// that has the series. An event of the user's own with the same id still has
/// that date, which says nothing of theirs.
#[tokio::test]
async fn an_answer_to_a_date_gone_asks_whoever_has_the_event() {
    let (_dir, ctx, _) = fixture().await;
    let weekly = |title: &str| {
        let mut event = invitation("weekly", title);
        event["calendarIds"] = json!({"b": true});
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event
    };
    let mut theirs = weekly("Their weekly");
    theirs["recurrenceOverrides"] = json!({"2026-12-28T09:00:00": {"excluded": true}});
    let mut alice = alice();
    alice.calendars.as_mut().unwrap().put_event(theirs);
    let (mut server, _) = calendars_server(
        vec![own_calendar("b", "Mine", 1)],
        vec![weekly("My weekly")],
    );
    server.sharing = Arc::new(std::sync::Mutex::new(
        [("c".to_owned(), alice)].into_iter().collect(),
    ));
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;

    let id = event_id(&ctx, "Their weekly").await;
    let queued = crate::caldav::task::QueuedAnswer {
        event_id: id,
        partstat: "DECLINED".into(),
        attendee: "me@test.dev".into(),
        comment: None,
        notify: true,
        meeting: None,
        calendar_id: None,
        // The second week's, which is gone.
        occurrence: Some(1_798_444_800_000),
        schedule: true,
        absent: false,
        mailed: false,
    };
    let connection = others(&ctx, 1).await.remove(0);
    let before = mock.calls("CalendarEvent/get").len();
    let has_it = calendars::answer(
        &ctx.calendar_db,
        &ctx.bus,
        &Place::theirs(&mock.connected, "c").unwrap(),
        connection.id,
        &event_row(&ctx, id).await,
        &queued,
    )
    .await;
    assert!(!has_it.unwrap());
    let asked = mock.calls("CalendarEvent/get").split_off(before);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["accountId"], "c");
    assert_eq!(mock.calls("CalendarEvent/set").len(), 0);
    mock.task.abort();
}

/// Whose calendars someone shares are, the account that has them, and their
/// names with whether the user has them turned on.
type Shares<'a> = (&'a str, &'a str, Vec<(&'a str, bool)>);

/// What others share, as the account's settings list it.
fn listed_by_owner(calendars: &JmapCalendars) -> Vec<Shares<'_>> {
    let each = calendars.others.iter().map(|theirs| {
        let calendars = theirs.calendars.iter();
        let calendars = calendars.map(|calendar| (calendar.name.as_str(), calendar.is_subscribed));
        let owner = theirs.owner.name.as_str();
        (
            owner,
            theirs.remote_account_id.as_str(),
            calendars.collect(),
        )
    });
    each.collect()
}

/// The account's settings list what others share beside the user's own
/// calendars, by whose it is and whether it is turned on or not.
#[tokio::test]
async fn others_calendars_are_listed_by_whose_they_are() {
    let (_dir, ctx, _) = fixture().await;
    let travel = turned_off(jmap_calendar("Default", "Travel", 1));
    let carol = on_stalwart("d", "carol@example.test", Some("Carol"), Some(Vec::new()));
    let (server, sharing) = sharing_with_me(vec![
        ("c", alice()),
        ("user2", on_cyrus("user2", "bob@example.test", vec![travel])),
        // None of their calendars is shared.
        ("d", carol),
        ("e", on_stalwart("e", "dan@example.test", Some("Dan"), None)),
    ]);
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    sync_others(&ctx, &mock).await;
    let listed = managed_calendars(&ctx, &mock).await;
    assert_eq!(calendar_names(&listed), ["Mine"]);
    assert!(!calendar_named(&listed, "Mine").shared);
    let alices = (
        "Alice Example",
        "c",
        vec![("Planning", true), ("Drafts", false)],
    );
    let bobs = ("user2", "user2", vec![("Travel", false)]);
    assert_eq!(listed_by_owner(&listed), [alices.clone(), bobs]);
    let planning = &listed.others[0].calendars[0];
    assert!(planning.shared && planning.may_write && planning.calendar_id.is_some());
    assert!(!planning.is_default, "it's the default one of its owner");

    // What the server can't say anything of now is as it last synced.
    for someone in sharing.lock().unwrap().values_mut() {
        someone.down = true;
    }
    let listed = managed_calendars(&ctx, &mock).await;
    assert_eq!(calendar_names(&listed), ["Mine"]);
    assert_eq!(listed_by_owner(&listed), [alices]);
    mock.task.abort();
}

/// A change goes to the account that has the calendar, whose id there may be
/// that of another one of the user's own.
#[tokio::test]
async fn a_change_goes_to_the_account_that_has_the_calendar() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    let theirs = others(&ctx, 1).await[0].id;
    let recolor = async |sharer: &str, color: &str| {
        let change = CalendarChange::Recolor {
            id: "b".into(),
            color: color.into(),
        };
        change_calendars_of(&ctx, &mock, Some(sharer), change).await
    };
    let (changed, listed) = recolor("c", "#8b5cf6").await.unwrap();
    assert!(changed);
    let planning = &listed.others[0].calendars[0];
    assert_eq!(planning.color.as_deref(), Some("#8b5cf6"));
    let sets = mock.calls("Calendar/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["accountId"], "c");
    let colored = [here("Planning", Some("#8b5cf6"), false)];
    assert_eq!(calendars_here(&ctx, theirs).await, colored);
    let mine = [here("Mine", None, true)];
    assert_eq!(calendars_here(&ctx, own).await, mine);

    // One that the server refuses says why and changes nothing here, as
    // does one to an account that shares nothing. But a color stays on this
    // device.
    refuse_changes(&sharing, "c");
    let rename = CalendarChange::Rename {
        id: "b".into(),
        name: "Plans".into(),
    };
    let refused = change_calendars_of(&ctx, &mock, Some("c"), rename).await;
    let error = refused.unwrap_err();
    assert!(error.to_string().contains("Not yours to change"), "{error}");
    let error = recolor("gone", "#26a269").await.unwrap_err();
    assert!(matches!(error, crate::error::CoreError::NotFound(_)));
    assert_eq!(calendars_here(&ctx, theirs).await, colored);
    let (changed, listed) = recolor("c", "#26a269").await.unwrap();
    assert!(changed);
    let planning = &listed.others[0].calendars[0];
    assert_eq!(planning.color.as_deref(), Some("#26a269"));
    let colored = [here("Planning", Some("#26a269"), false)];
    assert_eq!(calendars_here(&ctx, theirs).await, colored);
    assert_eq!(calendars_here(&ctx, own).await, mine);
    mock.task.abort();
}

/// Has the server refuse every change to the calendars of `account`.
fn refuse_changes(sharing: &Sharing, account: &str) {
    let mut sharing = sharing.lock().unwrap();
    let calendars = sharing.get_mut(account).unwrap().calendars.as_mut();
    calendars.unwrap().refuse_calendars =
        Some(json!({"type": "forbidden", "description": "Not yours to change"}));
}

/// So does a color chosen where the calendar shows, which names the calendar
/// and not whose it is.
#[tokio::test]
async fn a_color_goes_to_the_account_that_has_the_calendar() {
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let dir = tempfile::tempdir().unwrap();
    let credentials: CredentialStoreHandle = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let paths = Paths::for_tests(dir.path());
    let core = crate::Core::start_mail_ui_with_credentials(paths.clone(), credentials.clone())
        .await
        .unwrap();
    let ctx = SyncCtx::for_tests(
        core.db.clone(),
        core.calendar_db.clone(),
        Arc::new(paths),
        credentials,
    );
    jmap_account(&ctx).await;
    signed_in(&ctx, &mock).await;
    let own = calendars_offered(&ctx, &mock).await;
    follow(&ctx, &mock, &mut None).await;
    calendar_sync(&ctx, &mock, own).await;
    sync_others(&ctx, &mock).await;
    let theirs = others(&ctx, 1).await[0].id;
    let planning = ctx
        .calendar_db
        .read(move |conn| repo::caldav::connection_calendars(conn, theirs))
        .await
        .unwrap()
        .remove(0);

    // One the server refuses is on this device alone.
    for (color, refused) in [("#8b5cf6", false), ("#26a269", true)] {
        if refused {
            refuse_changes(&sharing, "c");
        }
        let chosen = core.set_calendar_color(planning.id, color).await.unwrap();
        assert_eq!(chosen.color.as_deref(), Some(color));
        assert_eq!(chosen.color_here, refused);
        let mine = [here("Mine", None, true)];
        assert_eq!(calendars_here(&ctx, own).await, mine);
    }
    let sets = mock.calls("Calendar/set");
    let accounts = sets.iter().map(|call| &call["accountId"]);
    assert_eq!(accounts.collect::<Vec<_>>(), ["c", "c"]);
    mock.task.abort();
}

/// Whoever shares something shows here from the first of their calendars
/// that the user turns on until the last one is turned off, at once.
#[tokio::test]
async fn someone_shows_while_any_of_their_calendars_is_on() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    turn(&sharing, false);
    let mock = server.start().await;
    let own = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, own).await;
    let mut asked = None;
    follow(&ctx, &mock, &mut asked).await;
    let mut turned = async |id: &str, subscribed: bool| {
        let change = CalendarChange::Subscribe {
            id: id.into(),
            subscribed,
        };
        let changed = change_calendars_of(&ctx, &mock, Some("c"), change).await;
        let (changed, listed) = changed.unwrap();
        // The next pass of mail, which asked before, leaves it as it is.
        follow(&ctx, &mock, &mut asked).await;
        let on = listed_by_owner(&listed).remove(0).2;
        let on = on.into_iter().map(|(_, on)| on).collect::<Vec<_>>();
        (changed, others(&ctx, 1).await.len(), on)
    };
    let mine = ("Dentist", "Mine");
    assert_eq!(turned("b", true).await, (true, 1, vec![true, false]));
    assert_eq!(people(&ctx).await, [person("Alice Example", ALICE, "c")]);
    sync_others(&ctx, &mock).await;
    let shown = showing(&[mine, ("In Planning", "Planning")]);
    assert_eq!(shown_events(&ctx).await, shown);

    assert_eq!(turned("c", true).await, (false, 1, vec![true, true]));
    assert_eq!(turned("b", false).await, (false, 1, vec![false, true]));
    sync_others(&ctx, &mock).await;
    let shown = showing(&[mine, ("In Drafts", "Drafts")]);
    assert_eq!(shown_events(&ctx).await, shown);

    assert_eq!(turned("c", false).await, (true, 0, vec![false, false]));
    assert_eq!(shown_events(&ctx).await, showing(&[mine]));
    mock.task.abort();
}
