//! Address books that others share with the user, a team's or another
//! person's, whose mailboxes aren't open here. The contacts in those the
//! user subscribed to sync beside the user's own, for as long as they are
//! shared.

use super::others_calendars_tests::{asked_for, open_mailbox};
use super::shared_mailbox_tests::{
    AtWork, mailbox_fixture, names, opened, start_worker, two_accounts,
};
use super::*;
use crate::carddav::discovery::DiscoveredAddressBook;
use crate::carddav::vcard::Card;
use crate::jmap::contacts::{self, ContactSync};
use crate::models::{AddressBookChange, CardDavKind, JmapAddressBooks};
use crate::sync::engine::AccountHandle;
use repo::jmap_contacts::ContactAccount;

const ALICE: &str = "alice@example.test";
const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

/// Address books, each with a contact named after it.
fn holding(books: Vec<Value>) -> MockContacts {
    let mut server = MockContacts::default();
    for book in books {
        let id = book["id"].as_str().unwrap();
        let name = format!("In {}", book["name"].as_str().unwrap());
        let email = format!("{id}@example.test");
        server.put_card(contact_card(&format!("c-{id}"), &name, &email, &[id]));
        server.put_book(book);
    }
    server
}

/// Someone as Stalwart has them, in its account `id`. The account goes by
/// their address, and so does their principal, which has their name as its
/// description. The Session lists contacts whatever they share.
fn on_stalwart(id: &str, address: &str, name: Option<&str>, shared: Option<Vec<Value>>) -> Someone {
    let principal = format!("p-{id}");
    Someone {
        account: json!({
            "name": address, "isPersonal": false, "isReadOnly": false,
            "accountCapabilities": {
                "urn:ietf:params:jmap:mail": {},
                CONTACTS: {"maxAddressBooksPerCard": null, "mayCreateAddressBook": false},
                "urn:ietf:params:jmap:principals:owner": {
                    "accountIdForPrincipal": "mail-account", "principalId": principal
                }
            }
        }),
        principal: Some(json!({
            "id": principal, "type": "individual", "name": address, "description": name,
            "email": address, "capabilities": {}
        })),
        contacts: shared.map(holding),
        ..Someone::default()
    }
}

/// Someone as Cyrus has them: their account goes by their login, and nothing
/// tells the address of whoever shares no calendar.
fn on_cyrus(login: &str, shared: Vec<Value>) -> Someone {
    Someone {
        account: json!({
            "name": login, "isPersonal": false, "isReadOnly": false,
            "accountCapabilities": {
                CONTACTS: {"maxAddressBooksPerCard": 1, "mayCreateAddressBook": false}
            }
        }),
        contacts: Some(holding(shared)),
        ..Someone::default()
    }
}

fn alice() -> Someone {
    let books = vec![
        address_book("b", "Clients", true),
        address_book("c", "Drafts", false),
    ];
    on_stalwart("c", ALICE, Some("Alice Example"), Some(books))
}

/// Alice while the Session has that account without contacts, as Cyrus has
/// whoever shares something else.
fn alice_without_contacts() -> Someone {
    let mut alice = on_stalwart("c", ALICE, None, None);
    let capabilities = &mut alice.account["accountCapabilities"];
    capabilities.as_object_mut().unwrap().remove(CONTACTS);
    alice
}

/// A server that has the user's own address book, Mine, and what `people`
/// share, each in their account.
fn sharing_with_me(people: Vec<(&str, Someone)>) -> (MockJmap, Sharing) {
    let own = holding(vec![address_book("b", "Mine", true)]);
    let people = people
        .into_iter()
        .map(|(account, someone)| (account.to_owned(), someone))
        .collect();
    let server = MockJmap {
        contacts: Some(Arc::new(std::sync::Mutex::new(own))),
        max_objects_in_get: 500,
        sharing: Arc::new(std::sync::Mutex::new(people)),
        ..MockJmap::default()
    };
    let sharing = server.sharing.clone();
    (server, sharing)
}

/// People who share an address book of their name each.
fn everyone<'a>(names: &[&'a str]) -> Vec<(&'a str, Someone)> {
    let someone = |name: &'a str| {
        let books = vec![address_book("b", name, true)];
        let address = format!("{name}@example.test");
        (name, on_stalwart(name, &address, None, Some(books)))
    };
    names.iter().copied().map(someone).collect()
}

/// Syncs the contacts of `account_id` and those that others share with it,
/// as its worker does in its idle time. Returns how often the server asked to
/// wait.
async fn sync_all(syncs: &mut ContactSync, ctx: &SyncCtx, account_id: i64, mock: &Mock) -> usize {
    syncs.again();
    turns(syncs, ctx, account_id, mock).await
}

/// Gives a turn to everyone who waits for one, as [`sync_all`] does.
async fn turns(syncs: &mut ContactSync, ctx: &SyncCtx, account_id: i64, mock: &Mock) -> usize {
    let mut waits = 0;
    while syncs.waits() {
        let taken = syncs.take_turn(ctx, account_id, &mock.connected).await;
        waits += usize::from(taken.is_err());
    }
    waits
}

/// How often the app was told since that contacts changed.
fn updates(told: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> usize {
    let mut updates = 0;
    while let Ok(event) = told.try_recv() {
        updates += usize::from(matches!(
            event,
            CoreEvent::ContactsUpdated { account_id: 1 }
        ));
    }
    updates
}

/// Lets `time` go by at once.
async fn wait(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// The contacts here, each with the address book it is in and whose that is.
async fn contacts_here(ctx: &SyncCtx) -> Vec<(String, String)> {
    let saved = saved_contacts(ctx).await.into_iter();
    saved
        .map(|(name, _, source, _)| (name, source.unwrap_or_default()))
        .collect()
}

async fn others(ctx: &SyncCtx, account_id: i64) -> Vec<ContactAccount> {
    ctx.db
        .read(move |conn| repo::jmap_contacts::others(conn, account_id))
        .await
        .unwrap()
}

/// Whose contacts sync beside the user's own, by their names, each with
/// their address and the account that holds them.
async fn people(ctx: &SyncCtx) -> Vec<(String, Option<String>, String)> {
    let others = others(ctx, 1).await.into_iter();
    others
        .map(|theirs| {
            let owner = theirs.owner.unwrap();
            (owner.name, owner.address, theirs.remote_account_id)
        })
        .collect()
}

fn person(name: &str, address: Option<&str>, account: &str) -> (String, Option<String>, String) {
    (name.into(), address.map(str::to_owned), account.into())
}

/// The accounts that were asked what they share, each time.
fn asked(mock: &Mock) -> Vec<String> {
    let calls = mock.calls("AddressBook/get").into_iter();
    calls
        .filter(asks_what_is_shared)
        .map(|call| call["accountId"].as_str().unwrap().to_owned())
        .collect()
}

/// Whether an AddressBook/get asks that: it reads less of each address book
/// than a sync or the account's settings.
fn asks_what_is_shared(arguments: &Value) -> bool {
    arguments["properties"] == json!(["id", "name", "isSubscribed"])
}

/// Turns Alice's address book Clients on or off for the user, as from
/// another device.
fn turn(sharing: &Sharing, on: bool) {
    let mut sharing = sharing.lock().unwrap();
    let contacts = sharing.get_mut("c").unwrap().contacts.as_mut().unwrap();
    contacts.put_book(address_book("b", "Clients", on));
}

/// What a test had the user subscribe to in `account`, or no longer, once
/// for each time.
fn turned(mock: &Mock, account: &str) -> Vec<Value> {
    let sets = mock.calls("AddressBook/set").into_iter();
    sets.filter(|call| call["accountId"] == account)
        .map(|call| call["update"].clone())
        .collect()
}

fn on(id: &str, on: bool) -> Value {
    json!({ id: {"isSubscribed": on} })
}

/// Changes the contact that each of them shares to Later, on the server.
fn change_everyones(sharing: &Sharing) {
    for someone in sharing.lock().unwrap().values_mut() {
        let contacts = someone.contacts.as_mut().unwrap();
        contacts.put_card(contact_card("c-b", "Later", "b@example.test", &["b"]));
    }
}

/// The address books whose contacts are up to date with that, in the order
/// they came here first.
async fn up_to_date(ctx: &SyncCtx) -> Vec<String> {
    let here = contacts_here(ctx).await.into_iter();
    here.filter(|(name, _)| name == "Later")
        .map(|(_, source)| source.split(" · ").next().unwrap().to_owned())
        .collect()
}

/// Everyone who has an address book the user subscribed to shows with it,
/// and under their name.
#[tokio::test]
async fn what_others_share_syncs_beside_the_users_own() {
    let (_dir, ctx, _) = fixture().await;
    let old = vec![address_book("b", "Old", true)];
    let mut mine_too = on_stalwart("f", "me@old.test", None, Some(old));
    mine_too.account["isPersonal"] = json!(true);
    let travel = vec![address_book("b", "Travel", false)];
    let suppliers = vec![address_book("Default", "Suppliers", true)];
    let (server, _) = sharing_with_me(vec![
        ("c", alice()),
        ("user2", on_cyrus("user2", suppliers)),
        // Nothing of hers is turned on, and he shares his mail alone.
        (
            "d",
            on_stalwart("d", "carol@example.test", Some("Carol"), Some(travel)),
        ),
        ("e", on_stalwart("e", "dan@example.test", None, None)),
        // Another account of the user's own.
        ("f", mine_too),
    ]);
    let mock = server.start().await;
    let mut told = ctx.bus.subscribe();
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert!(!syncs.failed());
    assert_eq!(
        people(&ctx).await,
        [
            person("Alice Example", Some(ALICE), "c"),
            person("user2", None, "user2"),
        ]
    );
    // Their ids are the same as the user's own, and so is the card's UID.
    let everything = showing(&[
        ("In Clients", "Clients · Alice Example"),
        ("In Mine", "Mine · me@test.dev"),
        ("In Suppliers", "Suppliers · user2"),
    ]);
    assert_eq!(contacts_here(&ctx).await, everything);
    // One question to everyone, and one of who they are for those it is for.
    assert_eq!(asked(&mock), ["c", "d", "e", "user2"]);
    let principals = mock.calls("Principal/get");
    assert_eq!(principals.len(), 1);
    assert_eq!(principals[0]["ids"], json!(["p-c"]));
    // The user's own show first, then who shares some, then theirs in turn.
    assert_eq!(updates(&mut told), 4);

    // With nothing changed, a request each tells so, and nothing reloads.
    let requests = mock.calls("request").len();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(mock.calls("request").len(), requests + 3);
    assert_eq!(contacts_here(&ctx).await, everything);
    assert!(told.try_recv().is_err());
    mock.task.abort();
}

/// Has the worker of account 1 run on a server where `people` share something
/// with it, and check for mail when asked alone.
async fn at_work(ctx: &SyncCtx, people: Vec<(&str, Someone)>) -> (Mock, Sharing, AtWork) {
    let (mut server, sharing) = sharing_with_me(people);
    let nothing = json!({
        "created": [], "updated": [], "destroyed": [], "hasMoreChanges": false
    });
    server.mailboxes = vec![mailbox("inbox-remote", "Inbox", Some("inbox"))];
    server.changes = Some(nothing.clone());
    server.mailbox_changes = Some(nothing);
    let mock = server.start().await;
    persist_session(ctx, 1, &mock.connected).await.unwrap();
    let password = "example-password".to_owned();
    credentials::store_async(ctx.credentials.clone(), 1, Slot::Password, password)
        .await
        .unwrap();
    let config = ctx.db.read(|conn| repo::accounts::get_config(conn, 1));
    let mut config = config.await.unwrap().unwrap();
    config.settings.push = false;
    config.settings.check_interval = crate::models::CheckInterval::Manual;
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let worker = start_worker(ctx, config);
    (mock, sharing, worker)
}

/// Asks the worker for a sync of contacts, and waits for its answer.
async fn ask_for_contacts(requests: &mpsc::Sender<oneshot::Sender<()>>) {
    let (done, answer) = oneshot::channel();
    requests.send(done).await.unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(20), answer).await;
    answered.expect("the worker answers").unwrap();
}

/// The account's worker brings everyone's contacts by itself, and answers
/// whoever asks for a sync of them once all are up to date.
#[tokio::test]
async fn the_worker_syncs_everyones_contacts() {
    let (_dir, ctx, _) = fixture().await;
    let people = everyone(&["Ann", "Ben", "Cleo"]);
    let (mock, sharing, (worker, requests, _kept)) = at_work(&ctx, people).await;
    ask_for_contacts(&requests).await;
    let everyones = ["In Ann", "In Ben", "In Cleo", "In Mine"];
    assert_eq!(names(&ctx).await, everyones);
    change_everyones(&sharing);
    ask_for_contacts(&requests).await;
    assert_eq!(up_to_date(&ctx).await, ["Ann", "Ben", "Cleo"]);
    worker.abort();
    mock.task.abort();
}

/// Waits until `done` holds, which something else brings about.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let waits = async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), waits)
        .await
        .unwrap_or_else(|_| panic!("{what}"));
}

/// Once the server asks to wait over someone's contacts, the whole account
/// does, as it would over its mail. A check asked for meanwhile ends a wait
/// whose time the server didn't name, and brings everyone's contacts too.
#[tokio::test]
async fn the_worker_keeps_a_wait_asked_for_over_someones_contacts() {
    for asks in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let people = everyone(&["Ann", "Ben", "Cleo"]);
        let (mock, sharing, (worker, requests, (commands, _settings))) =
            at_work(&ctx, people).await;
        ask_for_contacts(&requests).await;
        change_everyones(&sharing);
        let limit = |limited: bool| {
            sharing.lock().unwrap().get_mut("Ann").unwrap().limited = limited;
        };
        limit(true);
        ask_for_contacts(&requests).await;
        let pace = ctx.pace.account(1);
        until("the account waits", async || pace.paused().is_some()).await;
        limit(false);
        let asked = mock.calls("request").len();
        // That is a minute, give or take a quarter.
        wait(40 * SECOND).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(pace.paused().is_some());
        assert_eq!(mock.calls("request").len(), asked);
        assert_eq!(mock.calls("refused request").len(), 1);
        assert!(up_to_date(&ctx).await.is_empty());
        if asks {
            let check = SyncCmd::SyncNow { complete: None };
            commands.send(check).await.unwrap();
            let all = async || up_to_date(&ctx).await.len() == 3;
            until("the check brings everyone's contacts", all).await;
        } else {
            wait(40 * SECOND).await;
            ask_for_contacts(&requests).await;
        }
        assert_eq!(up_to_date(&ctx).await, ["Ann", "Ben", "Cleo"]);
        worker.abort();
        mock.task.abort();
    }
}

/// Everyone's contacts sync by themselves, so that mail goes in between,
/// with one request at a time. However often something changes, all of them
/// have their turn.
#[tokio::test]
async fn everyones_contacts_take_turns() {
    let (_dir, ctx, _) = fixture().await;
    let (mut server, sharing) = sharing_with_me(everyone(&["Ann", "Ben", "Cleo"]));
    server.delay = Some(|_, _| Some(Duration::from_millis(5)));
    server.at_once.store(1, Ordering::SeqCst);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    // The second turn finds out who shares some.
    for shown in [1, 1, 2, 3, 4] {
        assert!(syncs.waits());
        syncs.take_turn(&ctx, 1, &mock.connected).await.unwrap();
        assert_eq!(names(&ctx).await.len(), shown);
    }
    assert!(!syncs.waits() && !syncs.failed());

    // The user's own come twice before hers, and who shares some once.
    change_everyones(&sharing);
    for _ in 0..6 {
        syncs.again();
        syncs.take_turn(&ctx, 1, &mock.connected).await.unwrap();
    }
    assert_eq!(up_to_date(&ctx).await, ["Ann", "Ben", "Cleo"]);
    assert!(mock.calls("refused request").is_empty());
    mock.task.abort();
}

/// Everyone's contacts are on one server, so once it asks to wait over
/// someone's, all others wait too. They come first the next time.
#[tokio::test]
async fn a_server_that_asks_to_wait_is_left_alone_for_everyone() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(everyone(&["Ann", "Ben", "Cleo"]));
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(others(&ctx, 1).await.len(), 3);
    change_everyones(&sharing);
    let limit = |limited: bool| {
        sharing.lock().unwrap().get_mut("Ben").unwrap().limited = limited;
    };
    limit(true);
    for (refused, came) in [(1, &["Ann"][..]), (2, &["Ann", "Cleo"])] {
        assert_eq!(sync_all(&mut syncs, &ctx, 1, &mock).await, 1);
        assert!(syncs.failed());
        assert_eq!(mock.calls("refused request").len(), refused);
        assert_eq!(up_to_date(&ctx).await, came);
    }
    limit(false);
    assert_eq!(sync_all(&mut syncs, &ctx, 1, &mock).await, 0);
    assert!(!syncs.failed());
    assert_eq!(up_to_date(&ctx).await, ["Ann", "Ben", "Cleo"]);
    mock.task.abort();
}

/// Those who missed their turn take it after the next pass, whatever that is
/// for, and no one else is asked again for them.
#[tokio::test]
async fn only_those_who_missed_their_turn_go_again() {
    let (_dir, ctx, _) = fixture().await;
    let people = ["Ann", "Ben", "Cleo"];
    let (server, sharing) = sharing_with_me(everyone(&people));
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    change_everyones(&sharing);
    let asked = || {
        ["mail-account", "Ann", "Ben", "Cleo"]
            .map(|account| asked_for(&mock, "ContactCard/changes", account))
    };
    // Ben's account alone is in trouble. Then the server asks to wait over
    // Ann's, and the others miss their turns for it.
    for (trouble, missed, came) in [("Ben", [0, 0, 1, 0], 2), ("Ann", [0, 1, 1, 1], 0)] {
        for someone in sharing.lock().unwrap().values_mut() {
            let contacts = someone.contacts.as_mut().unwrap();
            contacts.put_card(contact_card("c-b", trouble, "b@example.test", &["b"]));
        }
        let change = |to: bool| {
            let mut sharing = sharing.lock().unwrap();
            let someone = sharing.get_mut(trouble).unwrap();
            if trouble == "Ben" {
                someone.down = to;
            } else {
                someone.limited = to;
            }
        };
        let current = async || {
            let names = names(&ctx).await.into_iter();
            names.filter(|name| name == trouble).count()
        };
        change(true);
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(current().await, came, "{trouble}");
        change(false);
        let before = asked();
        syncs.catch_up();
        turns(&mut syncs, &ctx, 1, &mock).await;
        let more: Vec<usize> = asked()
            .iter()
            .zip(before)
            .map(|(now, before)| now - before)
            .collect();
        assert_eq!(more, missed, "{trouble}");
        assert_eq!(current().await, 3, "{trouble}");
        assert!(!syncs.failed());
        syncs.catch_up();
        assert!(!syncs.waits(), "no one is left");
    }
    mock.task.abort();
}

/// So do the rest once two in a row don't reach the server. The next time
/// has them first, so that no one waits for good behind two whom the server
/// never answers for.
#[tokio::test]
async fn a_server_out_of_reach_is_left_alone_for_everyone() {
    let (_dir, ctx, _) = fixture().await;
    let names = ["Ann", "Ben", "Cleo", "Dora", "Eli"];
    let (server, sharing) = sharing_with_me(everyone(&names));
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    change_everyones(&sharing);
    let lose = |lost: &[&str]| {
        for (name, someone) in sharing.lock().unwrap().iter_mut() {
            someone.lost = lost.contains(&name.as_str());
        }
    };
    lose(&["Ann", "Cleo", "Dora"]);
    for came in [&["Ben"][..], &["Ben", "Eli"]] {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert!(syncs.failed());
        assert_eq!(up_to_date(&ctx).await, came);
    }
    lose(&[]);
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert!(!syncs.failed());
    assert_eq!(up_to_date(&ctx).await, names);
    mock.task.abort();
}

/// What goes wrong with one person's contacts leaves everyone else's alone.
/// Theirs stay as they are, and the account's settings say why until it is
/// over.
#[tokio::test]
async fn one_persons_trouble_is_no_one_elses() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(everyone(&["Ann", "Ben", "Cleo"]));
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    change_everyones(&sharing);
    let error = async || {
        let offered = ctx.db.read(|conn| repo::jmap_contacts::offered(conn));
        offered.await.unwrap().remove(0).last_error
    };
    assert_eq!(error().await, None);
    sharing.lock().unwrap().get_mut("Ben").unwrap().down = true;
    // The same reason again is no news.
    let mut told = ctx.bus.subscribe();
    for news in [3, 0, 0] {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert!(syncs.failed() && error().await.is_some());
        assert_eq!(names(&ctx).await, ["In Ben", "In Mine", "Later", "Later"]);
        assert_eq!(updates(&mut told), news);
    }

    sharing.lock().unwrap().get_mut("Ben").unwrap().down = false;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert!(!syncs.failed() && error().await.is_none());
    assert_eq!(up_to_date(&ctx).await, ["Ann", "Ben", "Cleo"]);
    assert_eq!(updates(&mut told), 1);
    mock.task.abort();
}

/// Everyone is asked once in a session, unless something changed. No server
/// tells of the first address book turned on on another device.
#[tokio::test]
async fn others_are_asked_again_now_and_then() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    turn(&sharing, false);
    let state = server.session_state.clone();
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    let mut seen = async || {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        (asked(&mock).len(), others(&ctx, 1).await.len())
    };
    assert_eq!(seen().await, (1, 0));
    turn(&sharing, true);
    assert_eq!(seen().await, (1, 0));
    // Hours later.
    wait(5 * HOUR).await;
    assert_eq!(seen().await, (1, 0));
    wait(HOUR).await;
    assert_eq!(seen().await, (2, 1));
    assert_eq!(seen().await, (2, 1));

    // Her account tells of the last one turned off, and with her gone,
    // everyone is asked again.
    turn(&sharing, false);
    assert_eq!(seen().await, (2, 0));
    assert_eq!(seen().await, (3, 0));

    // Another Session, which any answer tells of.
    turn(&sharing, true);
    *state.lock().unwrap() = "session-1";
    assert_eq!(seen().await, (4, 1));
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);
    mock.task.abort();
}

/// A server in trouble takes nothing away, and is asked again soon.
#[tokio::test]
async fn whoever_the_server_cant_say_anything_of_stays() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let nameless = server.principals_down.clone();
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let theirs = others(&ctx, 1).await;
    assert_eq!(theirs.len(), 1);

    let travel = vec![address_book("b", "Travel", true)];
    let mut bob = on_stalwart("d", "bob@example.test", Some("Bob"), Some(travel));
    bob.down = true;
    {
        let mut sharing = sharing.lock().unwrap();
        sharing.insert("d".into(), bob);
        sharing.get_mut("c").unwrap().down = true;
    }
    let own = client::SessionAccount::Own(None);
    let mock = Mock {
        connected: opened(&mock, own).await,
        ..mock
    };
    syncs.reconnected();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(others(&ctx, 1).await, theirs);
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);

    // They answer again, and who they are doesn't come. A name known already
    // stays, and a new one is what the session has.
    for someone in sharing.lock().unwrap().values_mut() {
        someone.down = false;
    }
    nameless.store(true, Ordering::SeqCst);
    let alice = person("Alice Example", Some(ALICE), "c");
    let before = asked(&mock).len();
    wait(4 * MINUTE).await;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(asked(&mock).len(), before);
    wait(MINUTE).await;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let bob = person("bob@example.test", None, "d");
    assert_eq!(people(&ctx).await, [alice.clone(), bob]);
    nameless.store(false, Ordering::SeqCst);
    wait(5 * MINUTE).await;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let bob = person("Bob", Some("bob@example.test"), "d");
    assert_eq!(people(&ctx).await, [alice, bob]);
    mock.task.abort();
}

/// What someone stops sharing leaves this device, whether the Session still
/// lists them or not. What the user changed there and couldn't go up stays,
/// on this device alone.
#[tokio::test]
async fn what_others_stop_sharing_leaves() {
    for still_listed in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let mut alice = alice();
        let zoe = contact_card("c-z", "Zoe", "zoe@example.test", &["b"]);
        alice.contacts.as_mut().unwrap().put_card(zoe);
        let (server, sharing) = sharing_with_me(vec![("c", alice)]);
        let mock = server.start().await;
        let mut syncs = ContactSync::new();
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(names(&ctx).await, ["In Clients", "In Mine", "Zoe"]);
        edit_contact(&ctx, "Zoe", |record| {
            record.details.emails[0].value = "zoe@new.example".into();
        })
        .await;
        {
            let mut sharing = sharing.lock().unwrap();
            if still_listed {
                sharing.get_mut("c").unwrap().contacts = None;
            } else {
                sharing.remove("c");
            }
        }
        let mut told = ctx.bus.subscribe();
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert!(!syncs.failed());
        assert!(others(&ctx, 1).await.is_empty());
        assert!(matches!(
            told.try_recv(),
            Ok(CoreEvent::ContactsUpdated { account_id: 1 })
        ));
        assert_eq!(names(&ctx).await, ["In Mine", "Zoe"]);
        let zoe = contact(&ctx, "Zoe").await;
        assert_eq!(zoe.email, "zoe@new.example");
        assert_eq!(sync_state(&zoe), crate::models::ContactSync::Detached);
        mock.task.abort();
    }
}

/// Deletes the saved contact named `name` as the contacts screen does.
async fn delete_contact(ctx: &SyncCtx, name: &str) {
    let contact = contact(ctx, name).await;
    ctx.db
        .write(move |conn| {
            repo::contact_entries::delete(conn, contact.id, contact.details.revision)
        })
        .await
        .unwrap();
}

/// Chooses the user's version of a contact in conflict, or the server's.
/// Returns whether that can be.
async fn choose(ctx: &SyncCtx, name: &str, mine: bool) -> bool {
    let contact = contact(ctx, name).await;
    let revision = contact.details.revision;
    let chosen = ctx
        .db
        .write(move |conn| repo::jmap_contacts::resolve_conflict(conn, contact.id, revision, mine));
    chosen.await.is_ok()
}

/// What the user changed in an address book that its owner no longer shares,
/// or has them only read from then on, can't go up. None of it is sent, and
/// nothing they wrote is lost.
#[tokio::test]
async fn changes_someone_no_longer_takes_stay_with_the_user() {
    use crate::models::ContactSync::{Conflict, Detached, Synced};
    let (_dir, ctx, _) = fixture().await;
    let books = ["b", "c", "d"].map(|id| address_book(id, &format!("Book {id}"), true));
    let (old, new) = ("old@example.test", "new@example.test");
    let mut alices = MockContacts {
        books: books.to_vec(),
        ..MockContacts::default()
    };
    for (name, books) in [
        ("Ann", &["b"][..]),
        ("Ben", &["b"]),
        ("Cleo", &["b", "c"]),
        ("Dora", &["b", "c"]),
        ("Eli", &["d"]),
        ("Fay", &["d"]),
    ] {
        alices.put_card(contact_card(&format!("c-{name}"), name, old, books));
    }
    let mut alice = on_stalwart("c", ALICE, Some("Alice Example"), None);
    alice.contacts = Some(alices);
    let (server, sharing) = sharing_with_me(vec![("c", alice)]);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    for name in ["Ann", "Cleo", "Eli"] {
        edit_contact(&ctx, name, move |record| {
            record.details.emails[0].value = new.into();
        })
        .await;
    }
    for name in ["Ben", "Dora", "Fay"] {
        delete_contact(&ctx, name).await;
    }
    // The address book b is no longer shared, and d is one to read.
    let change = |change: &dyn Fn(&mut MockContacts)| {
        let mut sharing = sharing.lock().unwrap();
        change(sharing.get_mut("c").unwrap().contacts.as_mut().unwrap());
    };
    let last = |may_write: bool| {
        let mut last = address_book("d", "Book d", true);
        last["myRights"]["mayWrite"] = json!(may_write);
        last
    };
    change(&|alices| {
        alices.unshare("b");
        alices.put_book(last(false));
    });
    let here = async || {
        let mut here = Vec::new();
        for (name, email, source, read_only) in saved_contacts(&ctx).await {
            let sync = sync_state(&contact(&ctx, &name).await);
            here.push((name, email, source.unwrap_or_default(), read_only, sync));
        }
        here
    };
    let shown = |name: &str, email: &str, source: &str, read_only: bool, sync| {
        let [name, email, source] = [name, email, source].map(str::to_owned);
        (name, email, source, read_only, sync)
    };
    let (in_c, in_d) = ("Book c · Alice Example", "Book d · Alice Example");
    let mut told = ctx.bus.subscribe();
    for news in [1, 0] {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert!(!syncs.failed());
        assert_eq!(updates(&mut told), news);
        assert_eq!(
            here().await,
            [
                shown("Ann", new, "", false, Detached),
                shown("Cleo", new, in_c, true, Conflict),
                shown("Dora", old, in_c, true, Synced),
                shown("Eli", new, in_d, true, Conflict),
                shown("Fay", old, in_d, true, Synced),
                shown(
                    "In Mine",
                    "b@example.test",
                    "Mine · me@test.dev",
                    false,
                    Synced
                ),
            ]
        );
    }
    assert!(mock.calls("ContactCard/set").is_empty());

    // The user can take the server's version then. Theirs goes up once an
    // address book takes it again, and only if they say so.
    assert!(!choose(&ctx, "Eli", true).await);
    assert!(choose(&ctx, "Cleo", false).await);
    change(&|alices| {
        let ann = contact_card("c-Ann", "Ann", old, &["b"]);
        alices.share(address_book("b", "Book b", true), vec![ann]);
        alices.put_book(last(true));
    });
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let both = "Book b, Book c · Alice Example";
    assert_eq!(
        here().await,
        [
            shown("Ann", new, "Book b · Alice Example", false, Conflict),
            shown("Cleo", old, both, false, Synced),
            shown("Dora", old, both, false, Synced),
            shown("Eli", new, in_d, false, Conflict),
            shown("Fay", old, in_d, false, Synced),
            shown(
                "In Mine",
                "b@example.test",
                "Mine · me@test.dev",
                false,
                Synced
            ),
        ]
    );
    assert!(mock.calls("ContactCard/set").is_empty());
    for name in ["Ann", "Eli"] {
        assert!(choose(&ctx, name, true).await);
    }
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    for name in ["Ann", "Eli"] {
        assert_eq!(sync_state(&contact(&ctx, name).await), Synced);
    }
    let there = {
        let sharing = sharing.lock().unwrap();
        let cards = &sharing["c"].contacts.as_ref().unwrap().cards;
        let changed = cards.iter().filter(|card| card.to_string().contains(new));
        let mut changed: Vec<String> = changed
            .map(|card| card["id"].as_str().unwrap().to_owned())
            .collect();
        changed.sort();
        changed
    };
    assert_eq!(there, ["c-Ann", "c-Eli"]);
    mock.task.abort();
}

/// A contact in address books that the user left off, or can't see, never
/// shows, and its photo isn't downloaded.
#[tokio::test]
async fn a_contact_in_address_books_that_are_off_stays_out() {
    let (_dir, ctx, _) = fixture().await;
    let with_photo = |name: &str, books: &[&str]| {
        let id = format!("c-{name}");
        let mut card = contact_card(&id, name, "her@example.test", books);
        card["media"] = json!({"p1": {
            "kind": "photo", "blobId": format!("photo-{name}"), "mediaType": "image/png"
        }});
        card
    };
    let mut alice = alice();
    let alices = alice.contacts.as_mut().unwrap();
    alices.put_card(with_photo("Yan", &["b", "unseen"]));
    alices.put_card(with_photo("Zoe", &["c", "unseen"]));
    let (mut server, sharing) = sharing_with_me(vec![("c", alice)]);
    server.blobs = vec![("photo-Yan", "his"), ("photo-Zoe", "hers")];
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    let mut shown = async || {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        (names(&ctx).await, mock.downloads.lock().unwrap().clone())
    };
    let here = ["In Clients", "In Mine", "Yan"].map(str::to_owned).to_vec();
    let his = vec!["photo-Yan".to_owned()];
    assert_eq!(shown().await, (here.clone(), his.clone()));
    {
        let mut sharing = sharing.lock().unwrap();
        let alices = sharing.get_mut("c").unwrap().contacts.as_mut().unwrap();
        let mut zoe = with_photo("Zoe", &["c", "unseen"]);
        zoe["emails"]["e1"]["address"] = json!("zoe@example.test");
        alices.put_card(zoe);
    }
    assert_eq!(shown().await, (here, his));
    mock.task.abort();
}

/// An address book turned on here while the server is being asked stays,
/// though the answer is from before that: the first one of someone's, and
/// one more when their others were turned off on another device.
#[tokio::test]
async fn what_is_turned_on_meanwhile_stays() {
    for shows_already in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let (mut server, sharing) = sharing_with_me(vec![("c", alice())]);
        server.delay = Some(|method, arguments| {
            let asks = method == "AddressBook/get" && asks_what_is_shared(arguments);
            asks.then_some(Duration::from_millis(500))
        });
        let mock = server.start().await;
        let mut syncs = ContactSync::new();
        if shows_already {
            sync_all(&mut syncs, &ctx, 1, &mock).await;
            syncs.reconnected();
        }
        turn(&sharing, false);
        let before = asked(&mock).len();
        let turned_on = async {
            while asked(&mock).len() == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let changed = change_books_of(&ctx, &mock, "c", subscribe("c", true)).await;
            changed.unwrap().0
        };
        let (_, came) = tokio::join!(sync_all(&mut syncs, &ctx, 1, &mock), turned_on);
        assert_eq!(came, !shows_already);
        assert_eq!(names(&ctx).await, ["In Drafts", "In Mine"]);
        // The next time it is asked again, and says the same.
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(asked(&mock).len(), before + 2);
        assert_eq!(names(&ctx).await, ["In Drafts", "In Mine"]);
        mock.task.abort();
    }
}

/// A photo is in the account of whoever's contact it is of.
#[tokio::test]
async fn their_photos_come_from_their_account() {
    let (_dir, ctx, _) = fixture().await;
    let mut alice = alice();
    let mut zoe = contact_card("c-z", "Zoe", "zoe@example.test", &["b"]);
    zoe["media"] = json!({"p1": {"kind": "photo", "blobId": "photo-1", "mediaType": "image/png"}});
    alice.contacts.as_mut().unwrap().put_card(zoe);
    let (mut server, _) = sharing_with_me(vec![("c", alice)]);
    server.blobs = vec![("photo-1", "her photo")];
    let mock = server.start().await;
    assert!(contacts::sync(&ctx, 1, &mock.connected).await);
    let hash = contact(&ctx, "Zoe").await.details.photo_hash.unwrap();
    let photo = ctx
        .db
        .read(move |conn| repo::contact_entries::photo_bytes(conn, &hash))
        .await
        .unwrap();
    assert_eq!(photo.as_deref(), Some(&b"her photo"[..]));
    mock.task.abort();
}

/// Has the accounts 1 and 2 read their mail from the mock's server.
async fn both_on(ctx: &SyncCtx, mock: &Mock) {
    let url = mock.connected.base_url.clone();
    ctx.db
        .write(move |conn| {
            conn.execute("UPDATE accounts SET jmap_url = ?1", [url])?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Someone whose mailbox opens here, or who has an account here, has their
/// contacts there: they move from the account they share them with in one
/// step, as they are, and come back to it once theirs is gone.
#[tokio::test]
async fn an_account_that_opens_takes_its_contacts_along() {
    for shared in [true, false] {
        let (_dir, ctx, _) = if shared {
            mailbox_fixture().await
        } else {
            two_accounts().await
        };
        let (server, _) = sharing_with_me(vec![("c", alice())]);
        let mock = server.start().await;
        both_on(&ctx, &mock).await;
        let mut syncs = ContactSync::new();
        let mut follow = async || {
            sync_all(&mut syncs, &ctx, 2, &mock).await;
            others(&ctx, 2).await.len()
        };
        assert_eq!(follow().await, 1);
        edit_contact(&ctx, "In Clients", |record| record.is_favorite = true).await;
        let before = contact(&ctx, "In Clients").await.id;

        // Its contacts show where they are until the mailbox has them.
        open_mailbox(&ctx, Some("c")).await;
        assert_eq!(follow().await, 1);
        let theirs = opened(&mock, client::SessionAccount::Shared("c")).await;
        let mut told = ctx.bus.subscribe();
        assert!(contacts::sync(&ctx, 1, &theirs).await);
        assert!(others(&ctx, 2).await.is_empty(), "shared {shared}");
        let own = contact_account(&ctx).await;
        assert_eq!((own.remote_account_id.as_str(), own.owner), ("c", None));
        assert!(told.try_recv().is_ok());
        let now = contact(&ctx, "In Clients").await;
        assert_eq!((now.id, now.is_favorite), (before, true));
        // A mailbox has none of what others share with whoever opens it.
        assert!(others(&ctx, 1).await.is_empty());

        // They stay there, also while a CardDAV server syncs them.
        let times = asked_for(&mock, "AddressBook/get", "c");
        assert_eq!(follow().await, 0);
        ctx.db
            .write(|conn| repo::jmap_contacts::give_way(conn, 1))
            .await
            .unwrap();
        assert_eq!(follow().await, 0);
        assert_eq!(asked_for(&mock, "AddressBook/get", "c"), times);

        // Then it closes, and opens again before anyone else has them.
        ctx.db
            .write(|conn| repo::jmap_contacts::set_available(conn, 1, false))
            .await
            .unwrap();
        if shared {
            assert_eq!(follow().await, 0, "it brings them itself");
        }
        open_mailbox(&ctx, None).await;
        assert_eq!(follow().await, 1);
        assert!(contacts::sync(&ctx, 1, &theirs).await);
        assert!(others(&ctx, 2).await.is_empty());
        mock.task.abort();
    }
}

/// Has a CardDAV server at `url` sync the contacts of `account_id`, signed
/// in to as `username`.
async fn carddav_server(ctx: &SyncCtx, account_id: i64, url: &str, username: &str) {
    let config = repo::carddav::CardDavConfig {
        account_id,
        kind: CardDavKind::Generic,
        base_url: url.to_owned(),
        username: username.to_owned(),
        principal_url: Some(format!("{url}principals/{username}/")),
        home_set_url: format!("{url}{username}/"),
        enabled: true,
        last_error: None,
    };
    ctx.db
        .write(move |conn| repo::carddav::upsert_config(conn, &config))
        .await
        .unwrap();
}

/// Disconnects the CardDAV server of `account_id`.
async fn disconnect(ctx: &SyncCtx, account_id: i64) {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::carddav::disconnect(&tx, account_id)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
}

/// So does someone whom a CardDAV server on the same site is signed in to
/// as.
#[tokio::test]
async fn who_a_carddav_server_here_signs_in_as_has_them_there() {
    let (_dir, ctx, _) = two_accounts().await;
    let suppliers = vec![address_book("Default", "Suppliers", true)];
    let bob = on_cyrus("user2", suppliers);
    let (server, _) = sharing_with_me(vec![("c", alice()), ("user2", bob)]);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    let mut shared = async || {
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        let people = people(&ctx).await.into_iter();
        people.map(|(_, _, account)| account).collect::<Vec<_>>()
    };
    assert_eq!(shared().await, ["c", "user2"]);
    let here = format!("{}/dav/", mock.connected.base_url);
    let elsewhere = "https://dav.elsewhere.test/";
    for (url, user, left) in [
        (here.as_str(), "Alice@example.test", &["user2"][..]),
        (&here, "user2", &["c"]),
        (&here, "carol@example.test", &["c", "user2"]),
        (&here, "", &["c", "user2"]),
        (elsewhere, ALICE, &["c", "user2"]),
    ] {
        carddav_server(&ctx, 2, url, user).await;
        assert_eq!(shared().await, left, "{user} at {url}");
        let listed = managed_books(&ctx, &mock.connected).await.others;
        let listed = listed.into_iter().map(|theirs| theirs.remote_account_id);
        assert_eq!(listed.collect::<Vec<_>>(), left, "{user} at {url}");
        disconnect(&ctx, 2).await;
        assert_eq!(shared().await, ["c", "user2"]);
    }
    // One address book's own address brings none of the others.
    carddav_server(&ctx, 2, &here, "user2").await;
    ctx.db
        .write(|conn| {
            conn.execute("UPDATE carddav_config SET principal_url = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(shared().await, ["c", "user2"]);
    mock.task.abort();
}

/// A CardDAV server that syncs the account's own contacts lists those of
/// others among them, so none of either sync over JMAP.
#[tokio::test]
async fn others_contacts_wait_with_the_accounts_own_for_carddav() {
    let (_dir, ctx, _) = fixture().await;
    let (server, _) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);
    let url = format!("{}/dav/", mock.connected.base_url);
    carddav_server(&ctx, 1, &url, "me").await;
    let requests = mock.calls("request").len();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(mock.calls("request").len(), requests);
    assert!(names(&ctx).await.is_empty());
    assert!(others(&ctx, 1).await.is_empty());

    // They come back with the account's own once it is gone.
    disconnect(&ctx, 1).await;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);
    mock.task.abort();
}

/// An address book on a CardDAV server: where it is, its name, and the UID of
/// the contact there, which is named after it.
type Listed = (&'static str, &'static str, &'static str);

/// Switches the contacts of `account_id` to the mock's server from its CardDAV
/// server, as [`switched_from`] does.
async fn switched_from_carddav(
    ctx: &SyncCtx,
    syncs: &mut ContactSync,
    mock: &Mock,
    account_id: i64,
    theirs: &'static [Listed],
) {
    let url = format!("{}/dav/card/", mock.connected.base_url);
    switched_from(ctx, syncs, mock, account_id, url, theirs).await;
}

/// Switches the contacts of `account_id` to the mock's server from the CardDAV
/// server at `url`, which lists those of others, `theirs`, among the user's
/// own, Mine. All of them are favorites.
async fn switched_from(
    ctx: &SyncCtx,
    syncs: &mut ContactSync,
    mock: &Mock,
    account_id: i64,
    url: String,
    theirs: &'static [Listed],
) {
    both_on(ctx, mock).await;
    carddav_server(ctx, account_id, &url, "me").await;
    ctx.db
        .write(move |conn| {
            let config = repo::carddav::get_config(conn, account_id)?.unwrap();
            let address = repo::accounts::get_config(conn, account_id)?.unwrap().email;
            let own = format!("{}/default", address.replace('@', "%40"));
            let mut listed: Vec<(&str, &str, &str)> = theirs.to_vec();
            listed.push((own.as_str(), "Mine", "c-b"));
            let found: Vec<_> = listed
                .iter()
                .map(|(path, name, _)| DiscoveredAddressBook {
                    url: format!("{url}{path}/"),
                    display_name: Some((*name).to_owned()),
                    read_only: false,
                    shared: *name != "Mine",
                })
                .collect();
            let tx = conn.transaction()?;
            repo::carddav::save_discovery(&tx, &config, &found, &[], false)?;
            for book in repo::carddav::list_addressbooks(&tx, Some(account_id))? {
                let name = book.display_name.unwrap();
                let (_, _, uid) = listed
                    .iter()
                    .find(|(_, listed, _)| *listed == name)
                    .unwrap();
                let document = vcard(
                    &format!("urn:uuid:{uid}"),
                    &format!("In {name}"),
                    "b@example.test",
                );
                let href = format!("{}{uid}.vcf", book.url);
                let card = Card::parse(document)?;
                repo::carddav::apply_remote(&tx, book.id, &href, Some("v1"), &card)?;
            }
            tx.execute("UPDATE contact_entries SET is_favorite = 1", [])?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    // The account's settings show meanwhile that its server has contacts.
    sync_all(syncs, ctx, account_id, mock).await;
    assert!(mock.calls("request").is_empty());
    disconnect(ctx, account_id).await;
}

/// The address books of others that a switch left to turn on again.
async fn left(ctx: &SyncCtx, account_id: i64) -> Vec<String> {
    let left = ctx
        .db
        .read(move |conn| repo::jmap_contacts::others_carried(conn, account_id));
    let left = left.await.unwrap().into_iter();
    left.map(|left| left.name).collect()
}

/// A CardDAV server lists others' address books among the user's. Those are
/// turned on once the user switches, and their contacts stay as they are.
#[tokio::test]
async fn others_contacts_come_along_from_carddav() {
    let (_dir, ctx, _) = fixture().await;
    let off = |name: &str| Some(vec![address_book("b", name, false)]);
    let mut carol = on_stalwart("d", "carol@example.test", Some("Carol"), off("Travel"));
    carol.down = true;
    let mut dan = on_stalwart("e", "dan@example.test", None, off("Garden"));
    dan.contacts.as_mut().unwrap().refuse_books = Some(json!({"type": "forbidden"}));
    let suppliers = vec![address_book("Default", "Suppliers", true)];
    let (server, sharing) = sharing_with_me(vec![
        ("c", alice()),
        ("d", carol),
        ("e", dan),
        ("user2", on_cyrus("user2", suppliers)),
    ]);
    turn(&sharing, false);
    let mock = server.start().await;
    let theirs = &[
        ("alice%40example.test/default", "Clients", "c-b"),
        ("alice%40example.test/drafts", "Drafts", "c-c"),
        ("carol%40example.test/default", "Travel", "c-b"),
        ("dan%40example.test/default", "Garden", "c-b"),
        ("me/user2.Default", "Suppliers", "c-Default"),
        // Shared no longer.
        ("erin%40example.test/default", "Erin", "c-b"),
    ];
    let mut syncs = ContactSync::new();
    switched_from_carddav(&ctx, &mut syncs, &mock, 1, theirs).await;
    let all = [
        "In Clients",
        "In Drafts",
        "In Erin",
        "In Garden",
        "In Mine",
        "In Suppliers",
        "In Travel",
    ];
    assert_eq!(names(&ctx).await, all);
    let mut before = HashMap::new();
    for name in all {
        before.insert(name, contact(&ctx, name).await.id);
    }

    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let both = json!({"b": {"isSubscribed": true}, "c": {"isSubscribed": true}});
    assert_eq!(turned(&mock, "c"), [both]);
    assert_eq!(turned(&mock, "e"), [on("b", true)]);
    assert_eq!(mock.calls("AddressBook/set").len(), 2);
    let expected = showing(&[
        ("In Clients", "Clients · Alice Example"),
        ("In Drafts", "Drafts · Alice Example"),
        ("In Mine", "Mine · me@test.dev"),
        ("In Suppliers", "Suppliers · user2"),
        // Her account couldn't say, so what was here stays for now.
        ("In Travel", ""),
    ]);
    assert_eq!(contacts_here(&ctx).await, expected);
    for (name, _) in &expected {
        let now = contact(&ctx, name).await;
        let kept = (now.id, now.is_favorite);
        assert_eq!(kept, (before[name.as_str()], true), "{name}");
    }
    assert_eq!(left(&ctx, 1).await, ["Travel"]);

    // She is asked again soon. What the user turned off meanwhile stays off,
    // and what was refused is theirs to try.
    {
        let mut sharing = sharing.lock().unwrap();
        sharing.get_mut("d").unwrap().down = false;
        let alices = sharing.get_mut("c").unwrap().contacts.as_mut().unwrap();
        alices.put_book(address_book("c", "Drafts", false));
    }
    wait(5 * MINUTE).await;
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(turned(&mock, "d"), [on("b", true)]);
    assert_eq!(mock.calls("AddressBook/set").len(), 3);
    let expected = showing(&[
        ("In Clients", "Clients · Alice Example"),
        ("In Mine", "Mine · me@test.dev"),
        ("In Suppliers", "Suppliers · user2"),
        ("In Travel", "Travel · Carol"),
    ]);
    assert_eq!(contacts_here(&ctx).await, expected);
    let travel = contact(&ctx, "In Travel").await;
    assert_eq!((travel.id, travel.is_favorite), (before["In Travel"], true));
    assert!(left(&ctx, 1).await.is_empty());
    mock.task.abort();
}

/// What others share on a CardDAV server of someone else's stays on this
/// device, as the user's own contacts from there do. The account's server has
/// none of it, also when the same people share something there.
#[tokio::test]
async fn others_contacts_from_another_server_stay_after_a_switch() {
    let (_dir, ctx, _) = fixture().await;
    let (server, _) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let theirs = &[
        ("alice%40example.test/family", "Family", "c-f"),
        ("alice%40example.test/drafts", "Drafts", "c-c"),
    ];
    let elsewhere = "https://dav.elsewhere.test/card/".to_owned();
    let mut syncs = ContactSync::new();
    switched_from(&ctx, &mut syncs, &mock, 1, elsewhere, theirs).await;
    assert!(left(&ctx, 1).await.is_empty());
    for name in ["In Drafts", "In Family"] {
        let before = contact(&ctx, name).await.id;
        for _ in 0..2 {
            sync_all(&mut syncs, &ctx, 1, &mock).await;
            let now = contact(&ctx, name).await;
            assert_eq!((now.id, now.is_favorite), (before, true), "{name}");
            assert_eq!(sync_state(&now), crate::models::ContactSync::Local);
        }
    }
    assert_eq!(
        names(&ctx).await,
        ["In Clients", "In Drafts", "In Family", "In Mine"]
    );
    assert!(turned(&mock, "c").is_empty());
    mock.task.abort();
}

/// Someone may have begun to share theirs since the Session was read, which
/// then has no account of theirs, or has it without contacts. What a switch
/// left of them waits for the next one.
#[tokio::test]
async fn what_a_switch_left_waits_for_a_session_with_its_owner() {
    for shares_mail in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let before = shares_mail.then(|| ("c", alice_without_contacts()));
        let (server, sharing) = sharing_with_me(before.into_iter().collect());
        let state = server.session_state.clone();
        let mock = server.start().await;
        sharing.lock().unwrap().insert("c".into(), alice());
        turn(&sharing, false);
        *state.lock().unwrap() = "session-1";
        let theirs = &[("alice%40example.test/default", "Clients", "c-b")];
        let mut syncs = ContactSync::new();
        switched_from_carddav(&ctx, &mut syncs, &mock, 1, theirs).await;
        let before = contact(&ctx, "In Clients").await.id;
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(left(&ctx, 1).await, ["Clients"]);
        assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);

        let own = client::SessionAccount::Own(None);
        let mock = Mock {
            connected: opened(&mock, own).await,
            ..mock
        };
        syncs.reconnected();
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(turned(&mock, "c"), [on("b", true)]);
        assert!(left(&ctx, 1).await.is_empty());
        let now = contact(&ctx, "In Clients").await;
        assert_eq!((now.id, now.is_favorite), (before, true));
        let source = now.details.source.unwrap();
        assert!(source.starts_with("Clients · "), "{source}");
        mock.task.abort();
    }
}

/// Once the user turned one of those on or off here, how it was before the
/// switch no longer counts, whenever its account answers again. Turned off,
/// its contacts go at once, whether or not the server's came meanwhile. A
/// mailbox has its address books in a list of its own, and its contacts go
/// with its next sync.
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
            ("alice%40example.test/default", "Clients", "c-b"),
            ("alice%40example.test/drafts", "Drafts", "c-c"),
        ];
        let mut syncs = ContactSync::new();
        switched_from_carddav(&ctx, &mut syncs, &mock, switched, theirs).await;
        sync_all(&mut syncs, &ctx, switched, &mock).await;
        assert_eq!(left(&ctx, switched).await, ["Clients", "Drafts"]);
        sharing.lock().unwrap().get_mut("c").unwrap().down = false;
        let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
        for subscribed in [true, false] {
            let clients = subscribe("b", subscribed);
            if in_mailbox {
                contacts::change_address_books(&ctx.db, 1, &mailbox, None, &clients)
                    .await
                    .unwrap();
            } else {
                let changed = change_books_of(&ctx, &mock, "c", clients).await;
                assert!(changed.unwrap().0);
            }
            if in_mailbox && !subscribed {
                assert!(contacts::sync(&ctx, 1, &mailbox).await);
            }
            let clients = subscribed.then_some("In Clients").into_iter();
            let here: Vec<_> = clients.chain(["In Drafts", "In Mine"]).collect();
            assert_eq!(names(&ctx).await, here);
            assert_eq!(left(&ctx, switched).await, ["Drafts"]);
        }
        sync_all(&mut syncs, &ctx, switched, &mock).await;
        let changes = [on("b", true), on("b", false), on("c", true)];
        assert_eq!(turned(&mock, "c"), changes);
        assert!(left(&ctx, switched).await.is_empty());
        if in_mailbox {
            assert!(contacts::sync(&ctx, 1, &mailbox).await);
        }
        assert_eq!(names(&ctx).await, ["In Drafts", "In Mine"]);
        let drafts = contact(&ctx, "In Drafts").await;
        assert!(drafts.is_favorite);
        assert_eq!(sync_state(&drafts), crate::models::ContactSync::Synced);
        mock.task.abort();
    }
}

/// One that waits while others of its owner's sync goes as well once the user
/// leaves it off, or once its owner has it no more. Nothing of theirs changes
/// then that would have their contacts listed again.
#[tokio::test]
async fn what_a_switch_left_goes_once_it_stays_off() {
    for left_off in [false, true] {
        let (_dir, ctx, _) = fixture().await;
        let (server, sharing) = sharing_with_me(vec![("c", alice())]);
        let alices = |change: fn(&mut MockContacts)| {
            let mut sharing = sharing.lock().unwrap();
            change(sharing.get_mut("c").unwrap().contacts.as_mut().unwrap());
        };
        alices(|contacts| contacts.busy = true);
        let mock = server.start().await;
        let theirs = &[
            ("alice%40example.test/default", "Clients", "c-b"),
            ("alice%40example.test/drafts", "Drafts", "c-c"),
        ];
        let mut syncs = ContactSync::new();
        switched_from_carddav(&ctx, &mut syncs, &mock, 1, theirs).await;
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert_eq!(left(&ctx, 1).await, ["Drafts"]);
        let clients = ("In Clients", "Clients · Alice Example");
        let mine = ("In Mine", "Mine · me@test.dev");
        let waiting = showing(&[clients, ("In Drafts", ""), mine]);
        assert_eq!(contacts_here(&ctx).await, waiting);

        alices(|contacts| contacts.busy = false);
        if left_off {
            let drafts = subscribe("c", false);
            change_books_of(&ctx, &mock, "c", drafts).await.unwrap();
            assert!(left(&ctx, 1).await.is_empty());
        } else {
            alices(|contacts| contacts.unshare("c"));
            wait(5 * MINUTE).await;
        }
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        assert!(left(&ctx, 1).await.is_empty());
        let here = contacts_here(&ctx).await;
        assert_eq!(here, showing(&[clients, mine]), "left off {left_off}");
        mock.task.abort();
    }
}

/// Alice's mailbox, open here as the account 1 by `address`, and what asks its
/// worker for a sync of its contacts. The rest is to keep meanwhile.
async fn alices_mailbox(
    address: &'static str,
) -> (SyncCtx, mpsc::Receiver<oneshot::Sender<()>>, impl Sized) {
    let (dir, mut ctx, _) = mailbox_fixture().await;
    let (requests, asked_to_sync) = mpsc::channel(4);
    let handle = AccountHandle::for_test_contacts(1, requests);
    let workers = Arc::new(tokio::sync::RwLock::new(HashMap::from([(1, handle)])));
    ctx.workers = Arc::downgrade(&workers);
    open_mailbox(&ctx, Some("c")).await;
    ctx.db
        .write(move |conn| {
            conn.execute("UPDATE accounts SET email = ?1 WHERE id = 1", [address])?;
            Ok(())
        })
        .await
        .unwrap();
    (ctx, asked_to_sync, (dir, workers))
}

/// Has the contact in Alice's Drafts changed here.
async fn edit_drafts(ctx: &SyncCtx) {
    edit_contact(ctx, "In Drafts", |record| {
        record.details.emails[0].value = "drafts@new.example".into();
    })
    .await;
}

/// The address books of someone whose mailbox opens here are turned on again
/// too. It has their contacts then as they were, whether it or the account
/// that opens it is first to sync, and whether or not the server calls their
/// account by its address. What they have no more goes, and a change made here
/// meanwhile waits beside their version.
#[tokio::test]
async fn a_mailboxs_contacts_come_along_from_carddav() {
    for (address, mailbox_first) in [
        (ALICE, false),
        (ALICE, true),
        ("clients@example.test", false),
        ("clients@example.test", true),
    ] {
        let (ctx, mut asked_to_sync, _kept) = alices_mailbox(address).await;
        let (server, sharing) = sharing_with_me(vec![("c", alice())]);
        turn(&sharing, false);
        let mock = server.start().await;
        let theirs = &[
            ("alice%40example.test/default", "Clients", "c-b"),
            ("alice%40example.test/drafts", "Drafts", "c-c"),
            ("alice%40example.test/former", "Former", "c-f"),
        ];
        let mut syncs = ContactSync::new();
        switched_from_carddav(&ctx, &mut syncs, &mock, 2, theirs).await;
        edit_drafts(&ctx).await;
        let clients = contact(&ctx, "In Clients").await.id;
        let drafts = contact(&ctx, "In Drafts").await.id;
        let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
        if mailbox_first {
            assert!(contacts::sync(&ctx, 1, &mailbox).await);
        }
        sync_all(&mut syncs, &ctx, 2, &mock).await;
        let both = json!({"b": {"isSubscribed": true}, "c": {"isSubscribed": true}});
        assert_eq!(turned(&mock, "c"), [both]);
        assert!(others(&ctx, 2).await.is_empty());
        assert!(asked_to_sync.try_recv().is_ok(), "{address}");
        assert!(contacts::sync(&ctx, 1, &mailbox).await);
        assert_eq!(names(&ctx).await, ["In Clients", "In Drafts", "In Mine"]);
        for (name, before, state) in [
            ("In Clients", clients, crate::models::ContactSync::Synced),
            ("In Drafts", drafts, crate::models::ContactSync::Conflict),
        ] {
            let now = contact(&ctx, name).await;
            assert_eq!((now.id, now.is_favorite), (before, true), "{name}");
            assert_eq!(sync_state(&now), state, "{name} by {address}");
        }
        // From then on they are the mailbox's business.
        wait(6 * HOUR).await;
        sync_all(&mut syncs, &ctx, 2, &mock).await;
        assert_eq!(asked(&mock), ["c"]);
        mock.task.abort();
    }
}

/// Their mailbox may open when who shares some is known after the switch, and
/// their contacts have yet to come. It has them then.
#[tokio::test]
async fn a_mailbox_that_opens_has_what_a_switch_left() {
    let (ctx, _requests, _kept) = alices_mailbox("clients@example.test").await;
    open_mailbox(&ctx, None).await;
    let (server, _) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let theirs = &[
        ("alice%40example.test/default", "Clients", "c-b"),
        ("alice%40example.test/former", "Former", "c-f"),
    ];
    let mut syncs = ContactSync::new();
    switched_from_carddav(&ctx, &mut syncs, &mock, 2, theirs).await;
    let before = contact(&ctx, "In Clients").await.id;
    syncs.again();
    for _ in 0..2 {
        syncs.take_turn(&ctx, 2, &mock.connected).await.unwrap();
    }
    assert_eq!(others(&ctx, 2).await.len(), 1);
    assert!(left(&ctx, 2).await.is_empty());
    let all = ["In Clients", "In Former", "In Mine"];
    assert_eq!(names(&ctx).await, all);

    open_mailbox(&ctx, Some("c")).await;
    let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
    assert!(contacts::sync(&ctx, 1, &mailbox).await);
    turns(&mut syncs, &ctx, 2, &mock).await;
    assert!(others(&ctx, 2).await.is_empty());
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);
    let now = contact(&ctx, "In Clients").await;
    assert_eq!((now.id, now.is_favorite), (before, true));
    mock.task.abort();
}

/// A mailbox whose owner shares no address book any more has none of that, but
/// for a change that never reached them.
#[tokio::test]
async fn what_a_switch_left_of_a_mailbox_without_contacts_goes() {
    let (ctx, mut asked_to_sync, _kept) = alices_mailbox("clients@example.test").await;
    let (server, _) = sharing_with_me(vec![("c", on_stalwart("c", ALICE, None, None))]);
    let mock = server.start().await;
    let theirs = &[
        ("alice%40example.test/default", "Clients", "c-b"),
        ("alice%40example.test/drafts", "Drafts", "c-c"),
    ];
    let mut syncs = ContactSync::new();
    switched_from_carddav(&ctx, &mut syncs, &mock, 2, theirs).await;
    edit_drafts(&ctx).await;
    sync_all(&mut syncs, &ctx, 2, &mock).await;
    assert!(left(&ctx, 2).await.is_empty());
    assert!(asked_to_sync.try_recv().is_ok());
    let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
    assert!(contacts::sync(&ctx, 1, &mailbox).await);
    assert_eq!(names(&ctx).await, ["In Drafts", "In Mine"]);
    mock.task.abort();
}

/// The mailbox's own Session may be from before they shared any. It has them
/// once its worker connects again.
#[tokio::test]
async fn what_a_switch_left_of_a_mailbox_waits_for_a_session_with_contacts() {
    let (ctx, _requests, _kept) = alices_mailbox("clients@example.test").await;
    let (server, sharing) = sharing_with_me(vec![("c", alice_without_contacts())]);
    let state = server.session_state.clone();
    let mock = server.start().await;
    let outdated = opened(&mock, client::SessionAccount::Shared("c")).await;
    sharing.lock().unwrap().insert("c".into(), alice());
    *state.lock().unwrap() = "session-1";
    let mock = Mock {
        connected: opened(&mock, client::SessionAccount::Own(None)).await,
        ..mock
    };
    let theirs = &[("alice%40example.test/default", "Clients", "c-b")];
    let mut syncs = ContactSync::new();
    switched_from_carddav(&ctx, &mut syncs, &mock, 2, theirs).await;
    let before = contact(&ctx, "In Clients").await.id;
    sync_all(&mut syncs, &ctx, 2, &mock).await;
    assert!(left(&ctx, 2).await.is_empty());
    // Any answer tells of the new one.
    let asked = vec![("AddressBook/get", json!({"accountId": "c", "ids": []}))];
    let using = ["urn:ietf:params:jmap:core", CONTACTS];
    outdated.calls(&using, asked).await.unwrap();
    assert!(contacts::sync(&ctx, 1, &outdated).await);
    assert_eq!(names(&ctx).await, ["In Clients", "In Mine"]);

    let mailbox = opened(&mock, client::SessionAccount::Shared("c")).await;
    assert!(contacts::sync(&ctx, 1, &mailbox).await);
    let now = contact(&ctx, "In Clients").await;
    assert_eq!((now.id, now.is_favorite), (before, true));
    assert_eq!(sync_state(&now), crate::models::ContactSync::Synced);
    mock.task.abort();
}

/// Pushes of the accounts whose contacts sync here are for the account's
/// worker, and those of their mail aren't.
#[tokio::test]
async fn pushes_of_others_contacts_reach_the_account() {
    let (_dir, ctx, _) = fixture().await;
    let travel = vec![address_book("b", "Travel", false)];
    let carol = on_stalwart("d", "carol@example.test", None, Some(travel));
    let (server, _) = sharing_with_me(vec![("c", alice()), ("d", carol)]);
    let mock = server.start().await;
    assert!(contacts::sync(&ctx, 1, &mock.connected).await);
    let interest = Interest::of(&ctx, 1, &mock.connected).await;
    let changed = json!({"Mailbox": "s1", "CalendarEvent": "s1", "ContactCard": "s1"});
    for (account, mail, theirs) in [
        ("mail-account", true, true),
        ("c", false, true),
        ("d", false, false),
    ] {
        let pushed = Pushed::of(&push(json!({account: changed})), &interest);
        assert_eq!(
            [pushed.mail, pushed.contacts, pushed.calendars],
            [mail, theirs, false],
            "{account}"
        );
    }
    mock.task.abort();
}

/// What the user adds to someone's address book, or changes there, goes to
/// that person's account, and never to one they may only read.
#[tokio::test]
async fn what_the_user_writes_in_someones_address_book_goes_to_them() {
    let (_dir, ctx, _) = fixture().await;
    let mut leads = address_book("a", "Leads", true);
    leads["myRights"]["mayWrite"] = json!(false);
    let books = vec![
        leads,
        address_book("b", "Clients", true),
        address_book("c", "Former", true),
    ];
    let alice = on_stalwart("c", ALICE, Some("Alice Example"), Some(books));
    let (server, sharing) = sharing_with_me(vec![("c", alice)]);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let theirs = others(&ctx, 1).await[0].id;
    assert!(contact(&ctx, "In Leads").await.details.read_only);
    edit_contact(&ctx, "In Clients", |record| {
        record.details.emails[0].value = "clients@new.example".into();
    })
    .await;
    let former = contact(&ctx, "In Former").await;
    ctx.db
        .write(move |conn| {
            repo::contact_entries::delete(conn, former.id, former.details.revision)?;
            let document = vcard("urn:uuid:eve", "Eve", "eve@example.test");
            let mut eve = Card::parse(document)?.record().clone();
            eve.account_ids = vec![1];
            eve.details.shared_by = Some(theirs);
            let id = repo::contact_entries::save(conn, &eve)?;
            repo::contact_entries::attach_new(conn, &eve, id)
        })
        .await
        .unwrap();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert!(!syncs.failed());
    let sets = mock.calls("ContactCard/set");
    assert!(!sets.is_empty() && sets.iter().all(|call| call["accountId"] == "c"));
    let mut there: Vec<(String, Value)> = {
        let sharing = sharing.lock().unwrap();
        let cards = sharing["c"].contacts.as_ref().unwrap().cards.iter();
        let email = |card: &Value| {
            let emails = card["emails"].as_object().unwrap();
            let first = emails.values().next().unwrap();
            first["address"].as_str().unwrap().to_owned()
        };
        let cards = cards.map(|card| (email(card), card["addressBookIds"].clone()));
        cards.collect()
    };
    there.sort_by(|one, other| one.0.cmp(&other.0));
    let expected = [
        ("a@example.test", "a"),
        ("clients@new.example", "b"),
        ("eve@example.test", "b"),
    ];
    let expected = expected.map(|(email, book)| (email.to_owned(), json!({ book: true })));
    assert_eq!(there, expected);
    let here = showing(&[
        ("Eve", "Clients · Alice Example"),
        ("In Clients", "Clients · Alice Example"),
        ("In Leads", "Leads · Alice Example"),
        ("In Mine", "Mine · me@test.dev"),
    ]);
    assert_eq!(contacts_here(&ctx).await, here);
    let eve = contact(&ctx, "Eve").await;
    assert_eq!(sync_state(&eve), crate::models::ContactSync::Synced);
    mock.task.abort();
}

/// Makes `change` to the address books of `sharer`, as the account's
/// settings do.
async fn change_books_of(
    ctx: &SyncCtx,
    mock: &Mock,
    sharer: &str,
    change: AddressBookChange,
) -> crate::error::Result<(bool, JmapAddressBooks)> {
    contacts::change_address_books(&ctx.db, 1, &mock.connected, Some(sharer), &change).await
}

fn subscribe(id: &str, subscribed: bool) -> AddressBookChange {
    AddressBookChange::Subscribe {
        id: id.into(),
        subscribed,
    }
}

/// Whose address books someone shares are, the account that has them, and
/// their names with whether the user has them turned on.
type Shares<'a> = (&'a str, &'a str, Vec<(&'a str, bool)>);

/// What others share, as the account's settings list it.
fn listed_by_owner(listed: &JmapAddressBooks) -> Vec<Shares<'_>> {
    let each = listed.others.iter().map(|theirs| {
        let books = theirs.books.iter();
        let books = books.map(|book| (book.name.as_str(), book.is_subscribed));
        let owner = theirs.owner.name.as_str();
        (owner, theirs.remote_account_id.as_str(), books.collect())
    });
    each.collect()
}

/// The account's settings list what others share beside the user's own
/// address books, by whose it is and whether it is turned on or not.
#[tokio::test]
async fn others_address_books_are_listed_by_whose_they_are() {
    let (_dir, ctx, _) = fixture().await;
    let mut clients = address_book("b", "Clients", true);
    clients["isDefault"] = json!(true);
    let books = vec![clients, address_book("c", "Drafts", false)];
    let alice = on_stalwart("c", ALICE, Some("Alice Example"), Some(books));
    let travel = vec![address_book("Default", "Travel", false)];
    let carol = on_stalwart("d", "carol@example.test", Some("Carol"), Some(Vec::new()));
    let (server, sharing) = sharing_with_me(vec![
        ("c", alice),
        ("user2", on_cyrus("user2", travel)),
        // None of their address books is shared.
        ("d", carol),
        ("e", on_stalwart("e", "dan@example.test", Some("Dan"), None)),
    ]);
    let mock = server.start().await;
    assert!(contacts::sync(&ctx, 1, &mock.connected).await);
    let listed = managed_books(&ctx, &mock.connected).await;
    assert_eq!(book_names(&listed), ["Mine"]);
    assert!(!listed.books[0].shared);
    let alices = (
        "Alice Example",
        "c",
        vec![("Clients", true), ("Drafts", false)],
    );
    let bobs = ("user2", "user2", vec![("Travel", false)]);
    assert_eq!(listed_by_owner(&listed), [alices.clone(), bobs]);
    let clients = &listed.others[0].books[0];
    assert!(clients.shared && clients.may_write && clients.may_delete);
    assert!(!clients.is_default, "it's the default one of its owner");

    // What the server can't say anything of now is as it last synced.
    for someone in sharing.lock().unwrap().values_mut() {
        someone.down = true;
    }
    let listed = managed_books(&ctx, &mock.connected).await;
    assert_eq!(book_names(&listed), ["Mine"]);
    assert_eq!(listed_by_owner(&listed), [alices]);
    mock.task.abort();
}

/// A change goes to the account that has the address book, whose id there may
/// be that of another one of the user's own.
#[tokio::test]
async fn a_change_goes_to_the_account_that_has_the_address_book() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let rename = |name: &str| AddressBookChange::Rename {
        id: "b".into(),
        name: name.into(),
    };
    let (changed, listed) = change_books_of(&ctx, &mock, "c", rename("Customers"))
        .await
        .unwrap();
    assert!(!changed, "whose contacts sync here is as before");
    assert_eq!(book_names(&listed), ["Mine"]);
    let books = vec![("Customers", true), ("Drafts", false)];
    assert_eq!(listed_by_owner(&listed), [("Alice Example", "c", books)]);
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let customers = [
        ("In Clients", "Customers · Alice Example"),
        ("In Mine", "Mine · me@test.dev"),
    ];
    assert_eq!(contacts_here(&ctx).await, showing(&customers));

    // One that the server refuses says why and changes nothing, as does one
    // to an account that shares nothing.
    let refuse = |error: Option<Value>| {
        let mut sharing = sharing.lock().unwrap();
        let contacts = sharing.get_mut("c").unwrap().contacts.as_mut();
        contacts.unwrap().refuse_books = error;
    };
    refuse(Some(
        json!({"type": "forbidden", "description": "Not yours to change"}),
    ));
    let delete = || AddressBookChange::Delete { id: "b".into() };
    for change in [rename("Plans"), delete()] {
        let refused = change_books_of(&ctx, &mock, "c", change).await;
        let error = refused.unwrap_err();
        assert!(error.to_string().contains("Not yours to change"), "{error}");
    }
    let nobody = change_books_of(&ctx, &mock, "gone", rename("Plans")).await;
    let error = nobody.unwrap_err();
    assert!(matches!(error, crate::error::CoreError::NotFound(_)));
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    assert_eq!(contacts_here(&ctx).await, showing(&customers));

    // The last one that is on takes everything of hers along.
    refuse(None);
    let (changed, listed) = change_books_of(&ctx, &mock, "c", delete()).await.unwrap();
    assert!(changed);
    let books = vec![("Drafts", false)];
    assert_eq!(listed_by_owner(&listed), [("Alice Example", "c", books)]);
    assert_eq!(names(&ctx).await, ["In Mine"]);
    assert_eq!(asked_for(&mock, "AddressBook/set", "c"), 4);
    assert_eq!(asked_for(&mock, "AddressBook/set", "mail-account"), 0);
    mock.task.abort();
}

/// Whoever shares something shows here from the first of their address books
/// that the user turns on until the last one is turned off, at once.
#[tokio::test]
async fn someone_shows_while_any_of_their_address_books_is_on() {
    let (_dir, ctx, _) = fixture().await;
    let (server, sharing) = sharing_with_me(vec![("c", alice())]);
    turn(&sharing, false);
    let mock = server.start().await;
    let mut syncs = ContactSync::new();
    sync_all(&mut syncs, &ctx, 1, &mock).await;
    let mut turn = async |id: &str, subscribed: bool| {
        let changed = change_books_of(&ctx, &mock, "c", subscribe(id, subscribed)).await;
        let (changed, listed) = changed.unwrap();
        let at_once = names(&ctx).await;
        // The next sync, which asked before, leaves it as it is.
        sync_all(&mut syncs, &ctx, 1, &mock).await;
        let on = listed_by_owner(&listed).remove(0).2;
        let on = on.into_iter().map(|(_, on)| on).collect::<Vec<_>>();
        (changed, on, at_once.len(), names(&ctx).await)
    };
    let shown =
        |list: &[&str]| -> Vec<String> { list.iter().map(|name| (*name).to_owned()).collect() };
    let clients = shown(&["In Clients", "In Mine"]);
    assert_eq!(turn("b", true).await, (true, vec![true, false], 1, clients));
    assert_eq!(
        people(&ctx).await,
        [person("Alice Example", Some(ALICE), "c")]
    );
    let both = shown(&["In Clients", "In Drafts", "In Mine"]);
    assert_eq!(turn("c", true).await, (false, vec![true, true], 2, both));
    let drafts = shown(&["In Drafts", "In Mine"]);
    assert_eq!(
        turn("b", false).await,
        (false, vec![false, true], 3, drafts)
    );
    let mine = shown(&["In Mine"]);
    assert_eq!(turn("c", false).await, (true, vec![false, false], 1, mine));
    mock.task.abort();
}
