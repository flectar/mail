//! The calendars and contacts of a shared mailbox, a team's or another
//! person's: those of its own account on the server, for as long as they are
//! shared (RFC 9670), beside those of the user, who opens it.

use super::*;
use crate::jmap::{calendars, contacts};
use crate::models::ContactSync;

/// What one of the server's types holds, which a test may change.
type Kept<T> = Arc<std::sync::Mutex<T>>;

/// [`fixture`], with the account 2, `owner@test.dev`, beside its own.
pub(super) async fn two_accounts() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                 SELECT 2, 'owner@test.dev', provider, auth_kind, 'owner', incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                        settings_json
                 FROM accounts WHERE id = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (dir, ctx, config)
}

/// The account of [`fixture`], as a mailbox shared with `owner@test.dev`, the
/// account 2, which signs in for both.
pub(super) async fn mailbox_fixture() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, _) = two_accounts().await;
    let config = ctx
        .db
        .write(|conn| {
            crate::db::testutil::share_account(conn, 1);
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    (dir, ctx, config)
}

/// A server that shares an account with the user, whose calendar, Planning,
/// has the event Standup, and whose address book, Clients, has Ada.
fn sharing_server() -> (MockJmap, Kept<MockCalendars>, Kept<MockContacts>) {
    let (mut server, calendars) = calendars_server(
        vec![writable_calendar("b", "Planning", 1)],
        vec![calendar_event("e1", &["b"], "Standup")],
    );
    let (with_contacts, contacts) = contacts_server(
        vec![address_book("b", "Clients", true)],
        vec![contact_card("c1", "Ada", "ada@example.test", &["b"])],
    );
    server.contacts = with_contacts.contacts;
    server.shared = true;
    (server, calendars, contacts)
}

/// Another connection to the mock's server, to `account` in its Session.
pub(super) async fn opened(mock: &Mock, account: client::SessionAccount<'_>) -> ConnectedClient {
    client::connect_as(
        crate::net::proxy::Owner::App,
        "reader@mail.example",
        "reader@mail.example",
        "example-password",
        &mock.connected.base_url,
        account,
    )
    .await
    .unwrap()
}

/// The names of the saved contacts.
pub(super) async fn names(ctx: &SyncCtx) -> Vec<String> {
    saved_contacts(ctx)
        .await
        .into_iter()
        .map(|(name, ..)| name)
        .collect()
}

async fn sync_contacts(ctx: &SyncCtx, mock: &Mock) -> bool {
    contacts::sync(ctx, 1, &mock.connected).await
}

/// The accounts on the server that `method` was asked for.
fn asked_of(mock: &Mock, method: &str) -> Vec<Value> {
    let mut accounts = mock
        .calls(method)
        .iter()
        .map(|call| call["accountId"].clone())
        .collect::<Vec<_>>();
    accounts.dedup();
    accounts
}

/// The user's own account holds their calendars and contacts, and the shared
/// one those of whoever owns it, though one sign-in opens both.
#[tokio::test]
async fn a_shared_mailbox_has_the_calendars_and_contacts_of_its_account() {
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    let own = opened(&mock, client::SessionAccount::Own(None)).await;
    for (connected, account) in [(&mock.connected, "mail-account"), (&own, "own-account")] {
        assert_eq!(connected.account_id, account);
        assert_eq!(
            calendars::remote_account(connected).as_deref(),
            Some(account)
        );
        assert_eq!(
            contacts::remote_account(connected).as_deref(),
            Some(account)
        );
    }
    // A server that has neither.
    let plain = MockJmap {
        shared: true,
        ..MockJmap::default()
    };
    let plain = plain.start().await;
    assert_eq!(calendars::remote_account(&plain.connected), None);
    assert_eq!(contacts::remote_account(&plain.connected), None);
    for mock in [mock, plain] {
        mock.task.abort();
    }
}

/// The shared mailbox, on a server its worker can sign in to.
async fn mailbox_on_a_server() -> (tempfile::TempDir, SyncCtx, Mock, AccountConfig) {
    let (dir, ctx, _) = mailbox_fixture().await;
    let nothing = json!({
        "created": [], "updated": [], "destroyed": [], "hasMoreChanges": false
    });
    let (mut server, ..) = sharing_server();
    server.mailboxes = vec![mailbox("inbox-remote", "Inbox", Some("inbox"))];
    server.changes = Some(nothing.clone());
    server.mailbox_changes = Some(nothing);
    let mock = server.start().await;
    persist_session(&ctx, 1, &mock.connected).await.unwrap();
    let url = mock.connected.base_url.clone();
    let mut config = ctx
        .db
        .write(move |conn| {
            conn.execute("UPDATE accounts SET jmap_url = ?1 WHERE id = 2", [&url])?;
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    credentials::store_async(
        ctx.credentials.clone(),
        2,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    config.settings.check_interval = crate::models::CheckInterval::Manual;
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    (dir, ctx, mock, config)
}

/// A worker at work, what takes requests to sync its contacts now, and what it
/// runs on while that is kept: the senders of its commands and settings.
pub(super) type AtWork = (
    tokio::task::JoinHandle<()>,
    mpsc::Sender<oneshot::Sender<()>>,
    (
        mpsc::Sender<SyncCmd>,
        watch::Sender<crate::models::AccountSettings>,
    ),
);

/// Starts the account's worker.
pub(super) fn start_worker(ctx: &SyncCtx, config: AccountConfig) -> AtWork {
    let (commands, rx) = mpsc::channel(4);
    let (contacts, contacts_rx) = mpsc::channel(1);
    let (changes, settings) = watch::channel(config.settings.clone());
    let worker = tokio::spawn(actor(
        ctx.clone(),
        config,
        rx,
        settings,
        FolderChecks::default(),
        (
            ContactRequests {
                rx: contacts_rx,
                waiting: Vec::new(),
            },
            mpsc::channel::<()>(1).1,
        ),
    ));
    (worker, contacts, (commands, changes))
}

/// The worker of a shared mailbox, which signs in as the account that opens
/// it, has its calendars and contacts sync as that of any account.
#[tokio::test]
async fn a_shared_mailbox_brings_its_calendars_and_contacts() {
    let (_dir, ctx, mock, config) = mailbox_on_a_server().await;
    let mut nudges = ctx.calendars.watch(1).await;
    let (worker, _contacts, _kept) = start_worker(&ctx, config);
    // The calendar task takes over from the nudge.
    tokio::time::timeout(Duration::from_secs(20), nudges.recv())
        .await
        .expect("its calendars are offered");
    let connection = jmap_connection(&ctx).await.unwrap();
    assert_eq!(connection.remote_account_id, "mail-account");
    calendar_sync(&ctx, &mock, connection.id).await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Standup", "Planning")])
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        while names(&ctx).await != ["Ada"] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("its contacts sync");
    for method in ["CalendarEvent/query", "ContactCard/query"] {
        assert_eq!(asked_of(&mock, method), ["mail-account"], "{method}");
    }
    worker.abort();
    mock.task.abort();
}

/// A check of a shared mailbox shows that the server of its sign-in is there,
/// also when the mailbox itself doesn't use push.
#[tokio::test]
async fn a_shared_mailbox_tells_the_push_of_its_sign_in_that_it_got_through() {
    let (_dir, ctx, mock, mut config) = mailbox_on_a_server().await;
    config.settings.push = false;
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let _listener = ctx.push_hubs.listen(&ctx, 2);
    let mut checks = ctx.push_hubs.checks(2);
    let (worker, _contacts, _kept) = start_worker(&ctx, config);
    tokio::time::timeout(Duration::from_secs(20), checks.wait())
        .await
        .expect("the hub never hears of it");
    worker.abort();
    mock.task.abort();
}

/// Someone may share their mail alone. Stalwart's Session lists calendars and
/// contacts for them all the same, and Cyrus's leaves them out.
#[tokio::test]
async fn mail_shared_alone_brings_no_calendars_or_contacts() {
    for session_withholds in [false, true] {
        let (_dir, ctx, _) = mailbox_fixture().await;
        let _nudges = ctx.calendars.watch(1).await;
        let mut events = ctx.bus.subscribe();
        let (mut server, ..) = sharing_server();
        server.session_withholds = session_withholds;
        let withheld = server.withheld.clone();
        *withheld.lock().unwrap() = vec!["calendars", "contacts"];
        let state = server.session_state.clone();
        let mock = server.start().await;
        assert_eq!(
            calendars::remote_account(&mock.connected).is_none(),
            session_withholds
        );
        let mut known = None;
        offer_calendars(&ctx, &mock, &mut known).await;
        assert_eq!(known, Some(None));
        assert!(jmap_connection(&ctx).await.is_none());
        assert!(sync_contacts(&ctx, &mock).await);
        assert!(offered_contacts(&ctx).await.is_empty());
        assert!(events.try_recv().is_err());
        // It asks for calendars once in a session.
        offer_calendars(&ctx, &mock, &mut known).await;
        let asked = mock.calls("CalendarEvent/get").len();
        assert_eq!(asked, usize::from(!session_withholds));

        // A calendar shared later makes it another Session, which any answer
        // tells of, and comes with the pass that hears of it.
        *withheld.lock().unwrap() = vec!["contacts"];
        *state.lock().unwrap() = "session-1";
        let mock = if session_withholds {
            known = None;
            let account = client::SessionAccount::Shared("mail-account");
            Mock {
                connected: opened(&mock, account).await,
                ..mock
            }
        } else {
            sync_contacts(&ctx, &mock).await;
            assert!(mock.connected.session_changed());
            mock
        };
        offer_calendars(&ctx, &mock, &mut known).await;
        assert_eq!(known, Some(Some("mail-account".to_owned())));
        let connection = jmap_connection(&ctx).await.expect("calendars offered");
        calendar_sync(&ctx, &mock, connection.id).await;
        assert_eq!(
            shown_events(&ctx).await,
            showing(&[("Standup", "Planning")])
        );
        assert!(offered_contacts(&ctx).await.is_empty());
        mock.task.abort();
    }
}

/// What someone stops sharing leaves this device, and what never reached the
/// server stays: it is all the user has of it.
#[tokio::test]
async fn calendars_and_contacts_leave_when_they_are_no_longer_shared() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let _nudges = ctx.calendars.watch(1).await;
    let (server, _calendars, contacts_there) = sharing_server();
    let card = contact_card("c2", "Bob", "bob@example.test", &["b"]);
    contacts_there.lock().unwrap().put_card(card);
    let (withheld, state) = (server.withheld.clone(), server.session_state.clone());
    let mock = server.start().await;
    let mut known = None;
    offer_calendars(&ctx, &mock, &mut known).await;
    let connection = jmap_connection(&ctx).await.unwrap().id;
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(names(&ctx).await, ["Ada", "Bob"]);
    edit_contact(&ctx, "Bob", |record| {
        record.details.emails[0].value = "bob@new.example".into();
    })
    .await;

    *withheld.lock().unwrap() = vec!["calendars", "contacts"];
    *state.lock().unwrap() = "session-1";
    // The calendar task may hear of it first, and says it as it is: the
    // server's own words are of an account that doesn't support a method.
    let gone = calendars::sync(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &[],
        "me@test.dev",
    )
    .await
    .unwrap_err();
    assert_eq!(
        gone.to_string(),
        calendars_gone().to_string(),
        "as from a server that has no calendars"
    );
    // The mailbox's next pass takes them off this device.
    offer_calendars(&ctx, &mock, &mut known).await;
    assert_eq!(known, Some(None));
    assert!(jmap_connection(&ctx).await.is_none());
    assert!(events_here(&ctx).await.is_empty());
    let mut events = ctx.bus.subscribe();
    assert!(sync_contacts(&ctx, &mock).await);
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::ContactsUpdated { account_id: 1 })
    ));
    assert!(offered_contacts(&ctx).await.is_empty());
    assert_eq!(names(&ctx).await, ["Bob"]);
    let bob = contact(&ctx, "Bob").await;
    assert_eq!(bob.email, "bob@new.example");
    assert_eq!(sync_state(&bob), ContactSync::Detached);

    // Shared again, they come back.
    withheld.lock().unwrap().clear();
    *state.lock().unwrap() = "session-2";
    offer_calendars(&ctx, &mock, &mut known).await;
    let connection = jmap_connection(&ctx).await.unwrap().id;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Standup", "Planning")])
    );
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(names(&ctx).await, ["Ada", "Bob"]);
    mock.task.abort();
}

/// So do contacts the user turned off for the mailbox, though no sync asks
/// the server for them.
#[tokio::test]
async fn contacts_turned_off_leave_when_they_are_no_longer_shared() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let withheld = server.withheld.clone();
    let mock = server.start().await;
    assert!(sync_contacts(&ctx, &mock).await);
    set_contacts_enabled(&ctx, false).await;
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(names(&ctx).await, ["Ada"]);
    *withheld.lock().unwrap() = vec!["contacts"];
    assert!(sync_contacts(&ctx, &mock).await);
    assert!(names(&ctx).await.is_empty());
    assert!(offered_contacts(&ctx).await.is_empty());
    mock.task.abort();
}

/// A server in trouble tells nothing of what is shared, so it all stays.
#[tokio::test]
async fn a_server_in_trouble_takes_nothing_away() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let (down, state) = (server.data_down.clone(), server.session_state.clone());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);

    down.store(true, Ordering::SeqCst);
    *state.lock().unwrap() = "session-1";
    let failed = calendars::sync(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &[],
        "me@test.dev",
    )
    .await
    .unwrap_err();
    assert_ne!(failed.to_string(), calendars_gone().to_string());
    let mut known = None;
    offer_calendars(&ctx, &mock, &mut known).await;
    assert_eq!(known, None, "asked again at the next pass");
    assert!(!sync_contacts(&ctx, &mock).await);
    assert!(jmap_connection(&ctx).await.is_some());
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Standup", "Planning")])
    );
    assert_eq!(offered_contacts(&ctx).await, [1]);
    assert_eq!(names(&ctx).await, ["Ada"]);
    mock.task.abort();
}

/// Everything goes to the account that is shared, the user's own changes to
/// it too, and none of it to their own account.
#[tokio::test]
async fn changes_go_to_the_shared_account() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    retitle(&ctx, "Standup", "Weekly").await;
    calendar_upload(&ctx, &mock, connection).await;
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    assert!(sync_contacts(&ctx, &mock).await);
    let trips = crate::models::CalendarChange::Create {
        name: "Trips".into(),
    };
    change_calendars(&ctx, &mock, trips).await.unwrap();
    let press = crate::models::AddressBookChange::Create {
        name: "Press".into(),
    };
    change_books(&ctx, &mock.connected, press).await.unwrap();
    // What comes after an upload is read back.
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    let calls = mock.calls.lock().unwrap().clone();
    for kind in ["Calendar", "CalendarEvent", "AddressBook", "ContactCard"] {
        let of_kind = calls
            .iter()
            .filter(|(method, _)| method.split_once('/').is_some_and(|(of, _)| of == kind))
            .collect::<Vec<_>>();
        for call in ["get", "changes", "set"] {
            let method = format!("{kind}/{call}");
            assert!(of_kind.iter().any(|(name, _)| *name == method), "{method}");
        }
        for (method, arguments) in of_kind {
            assert_eq!(arguments["accountId"], "mail-account", "{method}");
        }
    }
    mock.task.abort();
}

/// What the server won't tell a meeting's people of goes up without, for this
/// app to mail it, only where the user may send from the mailbox. Elsewhere
/// no one would hear of it, so it stays as the server refused it.
#[tokio::test]
async fn what_no_one_would_hear_of_stays_refused_in_a_shared_mailbox() {
    use crate::caldav::task::{OccurrenceChange, QueuedAnswer, QueuedOccurrence};
    for sends in [true, false] {
        let (_dir, ctx, _) = mailbox_fixture().await;
        let (mut server, calendars_there, _) = sharing_server();
        server.read_only = !sends;
        {
            let mut there = calendars_there.lock().unwrap();
            for mut meeting in [invitation("e2", "Offsite"), weekly_meeting("e3", "Retro")] {
                meeting["calendarIds"] = json!({"b": true});
                there.events.push(meeting);
            }
            there.refuse_scheduling = Some(json!({
                "type": "noSupportedScheduleMethods", "description": "No way to reach them"
            }));
        }
        let mock = server.start().await;
        assert_eq!(mock.connected.supports_submission, sends);
        let connection = calendars_offered(&ctx, &mock).await;
        calendar_sync(&ctx, &mock, connection).await;

        let review = meeting_here(&ctx, "Review", &["guest@example.com"], true).await;
        let synced = calendar_upload(&ctx, &mock, connection).await;
        assert_eq!(waits_to_go_up(&ctx, review).await, !sends);
        assert_eq!(
            synced
                .calendar_error
                .is_some_and(|error| error.contains("No way to reach them")),
            !sends
        );

        let offsite = event_id(&ctx, "Offsite").await;
        let answer = QueuedAnswer {
            event_id: offsite,
            partstat: "ACCEPTED".into(),
            attendee: "me@test.dev".into(),
            comment: None,
            notify: true,
            meeting: None,
            calendar_id: None,
            occurrence: None,
            schedule: true,
        };
        let row = event_row(&ctx, offsite).await;
        let answered = calendars::answer(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            &answer,
        )
        .await;
        assert_eq!(answered.is_ok(), sends, "{answered:?}");

        let retro = event_id(&ctx, "Retro").await;
        let renamed = QueuedOccurrence {
            event_id: retro,
            // The 28 December one, at 9:00 in Madrid.
            occurrence: 1_798_444_800_000,
            change: Some(OccurrenceChange {
                summary: Some("Last retro".into()),
                ..OccurrenceChange::default()
            }),
            at: 1_797_000_000_000,
            schedule: true,
        };
        let row = event_row(&ctx, retro).await;
        let changed = calendars::change_occurrence(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            &renamed,
        )
        .await;
        assert_eq!(changed.is_ok(), sends, "{changed:?}");

        let sets = mock.calls("CalendarEvent/set");
        let asked = sets
            .iter()
            .map(|set| set["sendSchedulingMessages"] == true)
            .collect::<Vec<_>>();
        let expected: &[bool] = if sends {
            &[true, false, true, false, true, false]
        } else {
            &[true, true, true]
        };
        assert_eq!(asked, expected);
        assert_eq!(owed_mail(&ctx).await.len(), if sends { 3 } else { 0 });

        // Once the server tells them, the answer goes, as its owner's.
        if !sends {
            calendars_there.lock().unwrap().refuse_scheduling = None;
            let row = event_row(&ctx, offsite).await;
            calendars::answer(
                &ctx.calendar_db,
                &ctx.bus,
                &mock.place(),
                connection,
                &row,
                &answer,
            )
            .await
            .unwrap();
            let sets = mock.calls("CalendarEvent/set");
            assert_eq!(sets.len(), 4);
            assert_eq!(sets[3]["accountId"], "mail-account");
            assert_eq!(sets[3]["sendSchedulingMessages"], json!(true));
            assert_eq!(
                sets[3]["update"],
                json!({"e2": {"participants/me/participationStatus": "accepted"}})
            );
            assert!(owed_mail(&ctx).await.is_empty());
        }
        mock.task.abort();
    }
}

/// A push of the mailbox's account wakes its worker and its calendar task,
/// and one of the user's own account, over the same connection, doesn't.
#[tokio::test]
async fn pushes_of_the_shared_account_reach_the_mailbox() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    let interest = Interest::of(&ctx, 1, &mock.connected).await;
    let changed = json!({"Mailbox": "s1", "CalendarEvent": "s1", "ContactCard": "s1"});
    for (account, reaches) in [("mail-account", true), ("own-account", false)] {
        let pushed = Pushed::of(&push(json!({account: changed})), &interest);
        assert_eq!(
            [pushed.mail, pushed.calendars, pushed.contacts],
            [reaches; 3],
            "{account}"
        );
    }
    mock.task.abort();
}

/// Removing a shared mailbox takes its contacts off this device, where those
/// of an account of the user's own stay.
#[tokio::test]
async fn contacts_of_a_removed_shared_mailbox_go_with_it() {
    for shared in [true, false] {
        let (_dir, ctx, _) = if shared {
            mailbox_fixture().await
        } else {
            fixture().await
        };
        let (mut server, ..) = sharing_server();
        server.shared = shared;
        let mock = server.start().await;
        assert!(sync_contacts(&ctx, &mock).await);
        assert_eq!(names(&ctx).await, ["Ada"]);
        ctx.db
            .write(|conn| {
                let tx = conn.transaction()?;
                repo::accounts::delete(&tx, 1)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();
        let left: &[&str] = if shared { &[] } else { &["Ada"] };
        assert_eq!(names(&ctx).await, left);
        mock.task.abort();
    }
}

/// The error of a server that offers no calendars.
fn calendars_gone() -> CoreError {
    CoreError::Jmap("the server no longer offers calendars".into())
}

/// The user's own contacts stay when their server has none any more, as they
/// may come back, where a shared mailbox's go.
#[tokio::test]
async fn the_users_own_contacts_stay_when_their_server_has_none() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, _contacts) = contacts_server(
        vec![address_book("b", "Clients", true)],
        vec![contact_card("c1", "Ada", "ada@example.test", &["b"])],
    );
    let mock = server.start().await;
    assert!(sync_contacts(&ctx, &mock).await);
    let plain = MockJmap::default().start().await;
    assert!(sync_contacts(&ctx, &plain).await);
    assert!(offered_contacts(&ctx).await.is_empty());
    assert_eq!(names(&ctx).await, ["Ada"]);
    for mock in [mock, plain] {
        mock.task.abort();
    }
}

/// A calendar or an address book someone shares comes as an update of it,
/// and no change tells of what is in it. One made while the user watches has
/// all of it told.
#[tokio::test]
async fn what_someone_shares_later_comes_whole() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, calendars_there, contacts_there) = sharing_server();
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    let listings = |mock: &Mock| {
        (
            mock.calls("CalendarEvent/query").len(),
            mock.calls("ContactCard/query").len(),
        )
    };
    assert_eq!(listings(&mock), (1, 1));

    calendars_there.lock().unwrap().share(
        writable_calendar("c", "Trips", 2),
        vec![calendar_event("e2", &["c"], "Lisbon")],
    );
    contacts_there.lock().unwrap().share(
        address_book("c", "Press", true),
        vec![contact_card("c2", "Bob", "bob@example.test", &["c"])],
    );
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Lisbon", "Trips"), ("Standup", "Planning")])
    );
    assert_eq!(names(&ctx).await, ["Ada", "Bob"]);
    assert_eq!(listings(&mock), (2, 2));

    {
        let mut calendars = calendars_there.lock().unwrap();
        calendars.put_calendar(writable_calendar("d", "Rooms", 3));
        calendars.put_event(calendar_event("e3", &["d"], "Interview"));
        let mut contacts = contacts_there.lock().unwrap();
        contacts.put_book(address_book("d", "Suppliers", true));
        contacts.put_card(contact_card("c3", "Cyd", "cyd@example.test", &["d"]));
    }
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(shown_events(&ctx).await.len(), 3);
    assert_eq!(names(&ctx).await, ["Ada", "Bob", "Cyd"]);
    assert_eq!(listings(&mock), (2, 2));

    // One of several that is no longer shared goes with what is in it, of
    // which no change tells either.
    calendars_there.lock().unwrap().unshare("b");
    contacts_there.lock().unwrap().unshare("c");
    calendar_sync(&ctx, &mock, connection).await;
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Interview", "Rooms"), ("Lisbon", "Trips")])
    );
    assert_eq!(names(&ctx).await, ["Ada", "Cyd"]);
    assert_eq!(listings(&mock), (2, 2));
    mock.task.abort();
}

/// The meetings of an account are whoever's owns it, whose address both
/// servers tell. The participant identities in it may be the user's own.
#[tokio::test]
async fn a_shared_account_schedules_for_whoever_owns_it() {
    let team = "mailto:Team@Example.test";
    for (owner, asks) in [
        (Some(Owner::Principal(team)), 1),
        (Some(Owner::Session(team)), 0),
        // One that says nothing of it, or names no address, schedules for no
        // one here, as a calendar whose server doesn't.
        (None, 0),
        (Some(Owner::Principal("https://example.test/team")), 1),
    ] {
        let (mut server, calendars_there, _) = sharing_server();
        calendars_there.lock().unwrap().identities = Some(vec![
            json!({"id": "i1", "name": "Me", "calendarAddress": "mailto:owner@test.dev"}),
        ]);
        server.owner = owner;
        let mock = server.start().await;
        let scheduling = calendars::scheduling(&mock.place()).await.unwrap();
        let known = matches!(
            owner,
            Some(Owner::Principal(address) | Owner::Session(address)) if address == team
        );
        assert_eq!(scheduling.auto_schedule, known);
        let expected: &[&str] = if known { &["team@example.test"] } else { &[] };
        assert_eq!(scheduling.addresses, expected);
        assert_eq!(mock.calls("Principal/get").len(), asks);
        assert!(mock.calls("ParticipantIdentity/get").is_empty());
        mock.task.abort();
    }
}

/// The calendar and the address book that new events and contacts go to are
/// a team's to choose, whose members may create others there too, and
/// another person's alone. The user's own are theirs whatever they may do.
#[tokio::test]
async fn defaults_of_a_shared_mailbox_are_a_teams_to_choose() {
    for (shared, may_create, chosen_here) in [
        (true, true, true),
        (true, false, false),
        (false, false, true),
    ] {
        let (_dir, ctx, _) = mailbox_fixture().await;
        let (mut server, calendars_there, contacts_there) = sharing_server();
        server.shared = shared;
        calendars_there.lock().unwrap().may_not_create = !may_create;
        contacts_there.lock().unwrap().may_not_create = !may_create;
        let mock = server.start().await;
        let calendars = managed_calendars(&ctx, &mock).await;
        let books = managed_books(&ctx, &mock.connected).await;
        for (kind, creates, has_default) in [
            ("calendars", calendars.may_create, calendars.has_default),
            ("address books", books.may_create, books.has_default),
        ] {
            assert_eq!(creates, may_create, "{kind}, shared {shared}");
            assert_eq!(has_default, chosen_here, "{kind}, shared {shared}");
        }
        mock.task.abort();
    }
}

/// Every calendar of a shared mailbox is someone else's, whatever its server
/// says of whom it is shared with, and so is one that comes later.
#[tokio::test]
async fn calendars_of_a_shared_mailbox_are_someone_elses() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, calendars_there, _) = sharing_server();
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let shared_in = async || {
        let mut calendars = ctx
            .calendar_db
            .read(move |conn| repo::caldav::connection_calendars(conn, connection))
            .await
            .unwrap()
            .into_iter()
            .map(|calendar| (calendar.display_name.unwrap(), calendar.shared_in))
            .collect::<Vec<_>>();
        calendars.sort();
        calendars
    };
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(shared_in().await, [("Planning".to_owned(), true)]);
    let trips = writable_calendar("c", "Trips", 2);
    calendars_there.lock().unwrap().share(trips, Vec::new());
    calendar_sync(&ctx, &mock, connection).await;
    let expected = [("Planning".to_owned(), true), ("Trips".to_owned(), true)];
    assert_eq!(shared_in().await, expected);
    // The account's settings warn that deleting one takes it from others.
    let listed = managed_calendars(&ctx, &mock).await;
    assert!(listed.calendars.iter().all(|calendar| calendar.shared));
    let books = managed_books(&ctx, &mock.connected).await;
    assert!(books.books.iter().all(|book| book.shared));

    // The user's own are theirs alone until they share one.
    let (_dir, ctx, _config) = fixture().await;
    let (server, _calendars) = calendars_server(vec![own_calendar("b", "Planning", 1)], Vec::new());
    let own = server.start().await;
    let connection = calendars_offered(&ctx, &own).await;
    calendar_sync(&ctx, &own, connection).await;
    let listed = managed_calendars(&ctx, &own).await;
    assert!(!listed.calendars[0].shared);
    let calendars = ctx
        .calendar_db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection))
        .await
        .unwrap();
    assert!(!calendars[0].shared_in);
    for mock in [mock, own] {
        mock.task.abort();
    }
}

/// Where the DAV servers of the account that opens the mailbox keep
/// calendars or address books, their base first, and whether these are the
/// mailbox's: servers list what is shared with a user along with their own.
fn on_the_openers_dav(mock: &Mock) -> [(String, String, bool); 5] {
    let site = mock.connected.base_url.as_str();
    let theirs = "team%40mail.example/default/";
    [
        // In a folder of whose they are, as on Stalwart, or among the user's
        // own with the name of whose they are, as on Cyrus.
        (site, theirs, true),
        (site, "owner/team@mail.example.Default/", true),
        (site, "owner%40test.dev/default/", false),
        (site, "owner/Default/", false),
        // Another server may have an account of that name too.
        ("https://dav.example", theirs, false),
    ]
    .map(|(site, path, shared)| {
        let base = format!("{site}/dav/");
        let url = format!("{base}{path}");
        (base, url, shared)
    })
}

/// A calendar of the shared mailbox that the CalDAV server of the account
/// that opens it syncs would show twice.
#[tokio::test]
async fn calendars_the_openers_caldav_syncs_stay_there() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let _nudges = ctx.calendars.watch(1).await;
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    let syncs = async || {
        offer_calendars(&ctx, &mock, &mut None).await;
        jmap_connection(&ctx).await.is_some()
    };
    for (base_url, url, theirs) in on_the_openers_dav(&mock) {
        let calendar = url.clone();
        let caldav = ctx
            .calendar_db
            .write(move |conn| {
                let config = repo::caldav::ConnectionConfig {
                    id: 0,
                    account_id: 2,
                    kind: crate::models::CalendarConnectionKind::Generic,
                    base_url,
                    username: "owner".into(),
                    principal_url: None,
                    home_set_url: None,
                    enabled: true,
                    last_error: None,
                };
                let id = repo::caldav::insert_connection(conn, &config)?;
                let config = repo::caldav::ConnectionConfig { id, ..config };
                let name = Some("Planning");
                repo::caldav::upsert_calendar(conn, &config, &calendar, name, None, false)?;
                Ok(id)
            })
            .await
            .unwrap();
        assert_eq!(syncs().await, !theirs, "{url}");
        ctx.calendar_db
            .write(move |conn| repo::caldav::remove_connection(conn, caldav))
            .await
            .unwrap();
        assert!(syncs().await, "without {url}");
    }
    mock.task.abort();
}

/// Saves the CardDAV server at `base_url` as that of the account that opens
/// the shared mailbox, with an address book at `url`, whose id it returns.
fn save_openers_carddav(
    conn: &rusqlite::Connection,
    base_url: &str,
    url: &str,
) -> crate::error::Result<i64> {
    let config = repo::carddav::CardDavConfig {
        account_id: 2,
        kind: crate::models::CardDavKind::Generic,
        base_url: base_url.into(),
        username: "owner".into(),
        principal_url: None,
        home_set_url: format!("{base_url}home/"),
        enabled: true,
        last_error: None,
    };
    repo::carddav::upsert_config(conn, &config)?;
    repo::carddav::upsert_addressbook(conn, 2, url, Some("Clients"), false)
}

/// So would its contacts, for as long as the opener's CardDAV server lists
/// them.
#[tokio::test]
async fn contacts_the_openers_carddav_syncs_stay_there() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    for (base_url, url, theirs) in on_the_openers_dav(&mock) {
        let book = url.clone();
        ctx.db
            .write(move |conn| save_openers_carddav(conn, &base_url, &book))
            .await
            .unwrap();
        assert!(sync_contacts(&ctx, &mock).await);
        let expected: &[&str] = if theirs { &[] } else { &["Ada"] };
        assert_eq!(names(&ctx).await, expected, "{url}");
        // Its settings show that the server has them either way.
        assert_eq!(offered_contacts(&ctx).await, [1]);
        ctx.db
            .write(|conn| repo::carddav::retain_addressbooks(conn, 2, &HashSet::new(), &[]))
            .await
            .unwrap();
        assert!(sync_contacts(&ctx, &mock).await);
        assert_eq!(names(&ctx).await, ["Ada"], "{url} no longer listed");
    }
    mock.task.abort();
}

/// Contacts the opener's CardDAV server synced stay when that one is
/// disconnected, and the mailbox takes over its own. One of the opener's with
/// the same UID, as when they passed theirs on, stays the opener's.
#[tokio::test]
async fn contacts_kept_from_the_openers_carddav_show_once() {
    let (_dir, ctx, _) = mailbox_fixture().await;
    let (server, ..) = sharing_server();
    let mock = server.start().await;
    let [(base_url, theirs, _), _, (_, own, _), ..] = on_the_openers_dav(&mock);
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET email = 'team@mail.example' WHERE id = 1",
                [],
            )?;
            for (url, name) in [(theirs, "Ada"), (own, "Ada Byron")] {
                let book = save_openers_carddav(conn, &base_url, &url)?;
                let ada = vcard("urn:uuid:c1", name, "ada@example.test");
                let ada = crate::carddav::vcard::Card::parse(ada)?;
                let href = format!("{url}c1.vcf");
                repo::carddav::apply_remote(conn, book, &href, Some("e1"), &ada)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert!(sync_contacts(&ctx, &mock).await);
    assert!(mock.calls("ContactCard/query").is_empty());
    ctx.db
        .write(|conn| {
            let tx = conn.transaction()?;
            repo::carddav::disconnect(&tx, 2)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    let states = async || {
        let mut states = Vec::new();
        for name in names(&ctx).await {
            let state = sync_state(&contact(&ctx, &name).await);
            states.push((name, state));
        }
        states
    };
    let mine = ("Ada Byron".to_owned(), ContactSync::Local);
    assert_eq!(
        states().await,
        [("Ada".to_owned(), ContactSync::Local), mine.clone()]
    );
    assert!(sync_contacts(&ctx, &mock).await);
    assert_eq!(
        states().await,
        [("Ada".to_owned(), ContactSync::Synced), mine.clone()]
    );
    // The mailbox's go with it once it is no longer shared.
    ctx.db
        .write(|conn| repo::jmap_contacts::forget(conn, 1))
        .await
        .unwrap();
    assert_eq!(states().await, [mine]);
    mock.task.abort();
}
