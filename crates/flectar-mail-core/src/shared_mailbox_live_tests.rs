//! The calendars and address books of shared mailboxes, and those shared
//! without mail, against a real Stalwart or Cyrus (#1294). Opt-in, as the
//! other tests with one: each needs disposable accounts of one on loopback,
//! named by the environment, and never runs in CI. Never point them at
//! accounts that matter.

use super::tests::{jmap_account, shared_ids};
use super::*;
use crate::jmap::client::{self, Answer, ConnectedClient};
use base64::Engine as _;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const HOUR: i64 = 60 * 60_000;
/// A PNG image of one pixel, in base64.
const PHOTO: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
/// Midnight UTC a week from now, the day of the tests' events: no one hears of
/// a meeting that is over.
static DAY: LazyLock<i64> = LazyLock::new(|| (now_ms() / (24 * HOUR) + 7) * 24 * HOUR);

/// What the environment variable `name` says.
fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"))
}

fn server() -> String {
    let url = var("FLECTAR_CONTACTS_TEST_URL");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "Only a disposable loopback server is allowed"
    );
    url
}

/// Someone on the server, at one of its accounts from another app.
struct Person(ConnectedClient);

impl Person {
    /// At the account `at`, or else at their own.
    async fn sign_in(url: &str, user: &str, password: &str, at: Option<&str>) -> Self {
        Self(
            client::connect_with(user, user, password, url, at)
                .await
                .unwrap(),
        )
    }

    fn on_cyrus(&self) -> bool {
        let contacts = "https://cyrusimap.org/ns/jmap/contacts";
        self.0.client.session().has_capability(contacts)
    }

    /// What `method` answers for the account, which must not fail.
    async fn call(&self, method: &str, arguments: Value) -> Value {
        self.call_in(&self.0.account_id, method, arguments).await
    }

    /// The same for the account `at`, which someone else shares.
    async fn call_in(&self, at: &str, method: &str, mut arguments: Value) -> Value {
        // Cyrus shares mail with one of them, and Stalwart with another.
        let using = [
            "urn:ietf:params:jmap:core",
            "urn:ietf:params:jmap:mail",
            "urn:ietf:params:jmap:mail:share",
            "urn:ietf:params:jmap:calendars",
            "urn:ietf:params:jmap:contacts",
            "urn:ietf:params:jmap:principals",
        ]
        .into_iter()
        .filter(|capability| self.0.client.session().has_capability(capability))
        .collect::<Vec<_>>();
        arguments["accountId"] = json!(at);
        let calls = vec![(method, arguments)];
        match self.0.calls(&using, calls).await.unwrap().pop() {
            Some(Answer::Done(answer)) => answer,
            other => panic!("{method}: {other:?}"),
        }
    }

    /// Makes `object` there, and returns its id.
    async fn create(&self, method: &str, object: Value) -> String {
        let answer = self.call(method, json!({"create": {"new": object}})).await;
        match answer["created"]["new"]["id"].as_str() {
            Some(id) => id.to_owned(),
            None => panic!("{method}: {answer:#}"),
        }
    }

    /// Lets `reader` do what `rights` say with the object `id`, or no longer
    /// see it with none.
    async fn share(&self, method: &str, id: &str, reader: &Self, rights: Value) {
        let path = format!("shareWith/{}", reader.0.account_id);
        let answer = self
            .call(method, json!({"update": {id: {path: rights}}}))
            .await;
        assert!(answer["updated"].get(id).is_some(), "{method}: {answer:#}");
    }

    /// The event with `title`, as the account has it.
    async fn event(&self, title: &str) -> Option<Value> {
        let found = self.call("CalendarEvent/query", json!({})).await;
        let events = json!({"ids": found["ids"]});
        let events = self.call("CalendarEvent/get", events).await;
        events["list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["title"] == title)
            .cloned()
    }

    /// The cards of the account's contacts, by their names.
    async fn cards(&self) -> BTreeMap<String, Value> {
        let found = self.call("ContactCard/query", json!({})).await;
        let cards = json!({"ids": found["ids"]});
        let cards = self.call("ContactCard/get", cards).await;
        let name = |card: &Value| card["name"]["full"].as_str().unwrap_or_default().to_owned();
        let cards = cards["list"].as_array().unwrap().iter();
        cards.map(|card| (name(card), card.clone())).collect()
    }

    /// The names of the account's contacts.
    async fn contacts(&self) -> Vec<String> {
        self.cards().await.into_keys().collect()
    }

    /// Has the account's inbox open for `reader` to read.
    async fn share_inbox(&self, reader: &Self) {
        let mailboxes = self.call("Mailbox/get", json!({"ids": null})).await;
        let mut mailboxes = mailboxes["list"].as_array().unwrap().iter();
        let inbox = mailboxes.find(|mailbox| mailbox["role"] == "inbox");
        let inbox = inbox.unwrap()["id"].as_str().unwrap();
        let rights = json!({"mayReadItems": true});
        self.share("Mailbox/set", inbox, reader, rights).await;
    }

    /// The mailto: address the server schedules by for the account's owner.
    async fn calendar_address(&self) -> String {
        let identities = json!({"ids": null});
        let identities = self.call("ParticipantIdentity/get", identities).await;
        let address = &identities["list"][0]["calendarAddress"];
        address.as_str().unwrap().to_owned()
    }
}

fn event(calendar: &str, title: &str, hour: i64, more: Value) -> Value {
    let start = chrono::DateTime::from_timestamp_millis(*DAY + hour * HOUR).unwrap();
    let mut event = json!({
        "@type": "Event", "version": "2.0", "uid": format!("{title}@live.test"),
        "title": title, "calendarIds": {calendar: true},
        "start": start.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "Etc/UTC",
        "duration": "PT1H"
    });
    let more = more.as_object().unwrap().clone();
    event.as_object_mut().unwrap().extend(more);
    event
}

/// A card in the address book `book`.
fn card(book: &str, name: &str, more: Value) -> Value {
    let mut card = json!({
        "@type": "Card", "version": "1.0", "uid": format!("{name}@live.test"),
        "addressBookIds": {book: true}, "name": {"@type": "Name", "full": name}
    });
    let more = more.as_object().unwrap().clone();
    card.as_object_mut().unwrap().extend(more);
    card
}

/// The rights to read a calendar, and `more`.
fn calendar_rights(more: &[&str]) -> Value {
    ["mayReadFreeBusy", "mayReadItems"]
        .iter()
        .chain(more)
        .map(|right| ((*right).to_owned(), json!(true)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// What `found` finds, once it finds something. Until then, for a minute at
/// most, the mailbox `account` is checked, as the user may ask for it.
async fn once<T>(
    core: &Core,
    account: i64,
    what: &str,
    mut found: impl AsyncFnMut() -> Option<T>,
) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = found().await {
            eprintln!("{what} after {:?}", started.elapsed());
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "not {what}");
        // It may not have come yet, or be gone.
        let _ = core.sync_accounts(Some(&[account])).await;
        core.sync_calendars_now().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The account of the one shared mailbox that opened with `owner`.
async fn shared_mailbox(core: &Core, owner: i64) -> Option<i64> {
    let ids = shared_ids(core, owner).await;
    let [(address, Some(_))] = &ids[..] else {
        assert!(ids.is_empty(), "{ids:?}");
        return None;
    };
    let address = address.clone();
    core.db
        .read(move |conn| repo::accounts::find_by_mailbox(conn, &address))
        .await
        .unwrap()
        .map(|found| found.id)
}

/// The mailbox's events of the tests' day.
async fn events_of(core: &Core, account: i64) -> Vec<CalendarEvent> {
    let events = core.list_events(*DAY, *DAY + 24 * HOUR).await.unwrap();
    let of_account = |event: &CalendarEvent| event.account_id == account;
    events.into_iter().filter(of_account).collect()
}

async fn titled(core: &Core, account: i64, title: &str) -> Option<CalendarEvent> {
    let events = events_of(core, account).await;
    let is_it = |event: &CalendarEvent| event.summary.as_deref() == Some(title);
    events.into_iter().find(is_it)
}

fn new_event(calendar: &Calendar, title: &str, hour: i64, guest: Option<&str>) -> CreateEventArgs {
    CreateEventArgs {
        account_id: calendar.account_id,
        calendar_id: Some(calendar.id),
        summary: title.into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: *DAY + hour * HOUR,
        ends_at: *DAY + (hour + 1) * HOUR,
        all_day: false,
        attendees: guest
            .map(|email| Address {
                name: None,
                email: email.into(),
            })
            .into_iter()
            .collect(),
        url: None,
    }
}

/// The event with `title` in `calendar`.
async fn event_in(core: &Core, calendar: &Calendar, title: &str) -> Option<CalendarEvent> {
    let events = events_of(core, calendar.account_id).await;
    events.into_iter().find(|event| {
        event.calendar_id == Some(calendar.id) && event.summary.as_deref() == Some(title)
    })
}

/// A meeting that the user adds to `calendar` of `owner`, who lets them write
/// all in it, is the owner's, and so is the user's answer to an invitation.
async fn meets_as_owner(core: &Core, calendar: &Calendar, owner: &Person) {
    let account = calendar.account_id;
    let address = owner.calendar_address().await;
    let by_owner = |event: &CalendarEvent| {
        let by = event.organizer.as_deref().unwrap_or_default();
        by.trim_start_matches("mailto:")
            .eq_ignore_ascii_case(address.trim_start_matches("mailto:"))
    };
    let review = new_event(calendar, "Review", 14, Some("zoe@example.test"));
    let review = core.create_event(review).await.unwrap();
    assert!(by_owner(&review), "{:?}", review.organizer);
    let there = once(core, account, "a meeting went up", async || {
        owner.event("Review").await
    })
    .await;
    let organizer = there["organizerCalendarAddress"].as_str().unwrap();
    assert!(organizer.eq_ignore_ascii_case(&address), "{there:#}");
    assert_eq!(there["isOrigin"], json!(true), "{there:#}");
    let review = event_in(core, calendar, "Review").await.unwrap();
    assert!(review.editable && by_owner(&review), "{review:?}");

    let participant = |address: &str, roles: Value, status: &str| {
        json!({
            "@type": "Participant", "calendarAddress": address, "roles": roles,
            "participationStatus": status, "expectReply": status == "needs-action"
        })
    };
    let zoe = "mailto:zoe@example.test";
    let kickoff = json!({
        "organizerCalendarAddress": zoe,
        "participants": {
            "zoe": participant(zoe, json!({"owner": true, "chair": true}), "accepted"),
            "owner": participant(&address, json!({"required": true}), "needs-action")
        }
    });
    let kickoff = event(&calendar.url, "Kickoff", 16, kickoff);
    owner.create("CalendarEvent/set", kickoff).await;
    let kickoff = once(core, account, "an invitation came", async || {
        event_in(core, calendar, "Kickoff").await
    })
    .await;
    assert!(kickoff.answerable && !kickoff.editable, "{kickoff:?}");
    core.rsvp_event(RsvpEventArgs {
        event_id: kickoff.id,
        response: "accepted".into(),
        comment: None,
        notify: true,
        occurrence: None,
    })
    .await
    .unwrap();
    once(core, account, "the owner has accepted", async || {
        let kickoff = owner.event("Kickoff").await.unwrap();
        let participants = kickoff["participants"].as_object().unwrap();
        let of_owner = |participant: &&Value| {
            let theirs = participant["calendarAddress"].as_str().unwrap_or_default();
            theirs.eq_ignore_ascii_case(&address)
        };
        let theirs = participants.values().find(of_owner).unwrap();
        (theirs["participationStatus"] == "accepted").then_some(())
    })
    .await;
}

/// The server invites `guest` to a meeting added to `calendar`, and tells
/// them once it is deleted here.
async fn guest_hears(core: &Core, calendar: &Calendar, title: &str, guest: &Person) {
    let account = calendar.account_id;
    let address = guest.calendar_address().await;
    let address = address.trim_start_matches("mailto:");
    let meeting = new_event(calendar, title, 17, Some(address));
    core.create_event(meeting).await.unwrap();
    once(core, account, "a guest was invited", async || {
        guest.event(title).await
    })
    .await;
    let meeting = event_in(core, calendar, title).await.unwrap();
    core.delete_event(meeting.id, false).await.unwrap();
    once(core, account, "it was cancelled", async || {
        let left = guest.event(title).await;
        left.is_none_or(|event| event["status"] == "cancelled")
            .then_some(())
    })
    .await;
}

/// Calendars and address books that someone shares along with their mail
/// open here with it, let the user do what their owner lets them, and go
/// once they are no longer shared. The owner is named by
/// FLECTAR_CONTACTS_TEST_OTHER_USER and FLECTAR_CONTACTS_TEST_OTHER_PASSWORD, and the
/// user by FLECTAR_CONTACTS_TEST_USER and FLECTAR_CONTACTS_TEST_PASSWORD.
#[tokio::test]
#[ignore = "needs two disposable Stalwart or Cyrus accounts on loopback"]
async fn real_server_shares_calendars_and_address_books_with_mail() {
    let url = server();
    let (user, password) = (
        var("FLECTAR_CONTACTS_TEST_USER"),
        var("FLECTAR_CONTACTS_TEST_PASSWORD"),
    );
    let me = Person::sign_in(&url, &user, &password, None).await;
    let owner = Person::sign_in(
        &url,
        &var("FLECTAR_CONTACTS_TEST_OTHER_USER"),
        &var("FLECTAR_CONTACTS_TEST_OTHER_PASSWORD"),
        None,
    )
    .await;
    let calendar = owner
        .create("Calendar/set", json!({"name": "Planning"}))
        .await;
    let book = owner
        .create("AddressBook/set", json!({"name": "Clients"}))
        .await;
    let standup = event(&calendar, "Standup", 9, json!({}));
    owner.create("CalendarEvent/set", standup).await;
    let dentist = event(&calendar, "Dentist", 11, json!({"privacy": "private"}));
    owner.create("CalendarEvent/set", dentist).await;
    let address = json!({"@type": "EmailAddress", "address": "ada@example.test"});
    let ada = card(&book, "Ada", json!({"emails": {"e1": address}}));
    owner.create("ContactCard/set", ada).await;
    owner.share_inbox(&me).await;

    // The mail alone brings neither.
    let directory = tempfile::tempdir().unwrap();
    let (core, account) = jmap_account(&directory, &url, (&user, &password), None).await;
    core.resume_signed_in(account).await.unwrap();
    let shared = once(&core, account, "the mailbox came", async || {
        shared_mailbox(&core, account).await
    })
    .await;
    core.sync_accounts(Some(&[shared])).await.unwrap();
    let offers = async || {
        let calendars = core.list_calendar_connections().await.unwrap();
        let contacts = core.list_jmap_contacts().await.unwrap();
        (
            calendars.iter().any(|offered| offered.account_id == shared),
            contacts.iter().any(|offered| offered.account_id == shared),
        )
    };
    assert_eq!(offers().await, (false, false));

    // Shared later, they come at a check of the mail, and whether they sync
    // is the server's to say until the user does.
    let share_calendar = async |rights: &[&str]| {
        let rights = calendar_rights(rights);
        owner.share("Calendar/set", &calendar, &me, rights).await;
    };
    share_calendar(&[]).await;
    owner
        .share("AddressBook/set", &book, &me, json!({"mayRead": true}))
        .await;
    once(&core, shared, "calendars and contacts came", async || {
        (offers().await == (true, true)).then_some(())
    })
    .await;
    let listed = core.jmap_calendars(shared).await.unwrap().calendars;
    let [planning] = &listed[..] else {
        panic!("{listed:?}");
    };
    assert_eq!((&planning.id, &*planning.name), (&calendar, "Planning"));
    assert!(planning.shared && !planning.may_write && !planning.may_delete);
    let listed = core.jmap_address_books(shared).await.unwrap().books;
    let [clients] = &listed[..] else {
        panic!("{listed:?}");
    };
    assert_eq!((&clients.id, &*clients.name), (&book, "Clients"));
    assert!(clients.shared && !clients.may_write && !clients.may_delete);
    let on_at_first = owner.on_cyrus();
    assert_eq!(planning.is_subscribed, on_at_first);
    assert_eq!(clients.is_subscribed, on_at_first);
    if !on_at_first {
        let id = calendar.clone();
        let subscribed = true;
        let turn_on = CalendarChange::Subscribe { id, subscribed };
        core.change_jmap_calendars(shared, None, turn_on)
            .await
            .unwrap();
        let id = book.clone();
        let turn_on = AddressBookChange::Subscribe { id, subscribed };
        core.change_jmap_address_books(shared, None, turn_on)
            .await
            .unwrap();
    }

    // To be read alone, nothing can be changed, and what is private shows
    // its time.
    let standup = once(&core, shared, "events came", async || {
        titled(&core, shared, "Standup").await
    })
    .await;
    assert!(!standup.editable && !standup.private);
    assert_eq!(standup.starts_at, *DAY + 9 * HOUR);
    let events = events_of(&core, shared).await;
    let others = events.iter().filter(|event| event.id != standup.id);
    let [private] = others.collect::<Vec<_>>()[..] else {
        panic!("{events:?}");
    };
    assert!(private.private && !private.editable, "{private:?}");
    assert_eq!(
        (&private.summary, private.starts_at),
        (&None, *DAY + 11 * HOUR)
    );
    let here = async || {
        let calendars = core.list_calendars(Some(shared)).await.unwrap();
        let [calendar] = &calendars[..] else {
            panic!("{calendars:?}");
        };
        calendar.clone()
    };
    assert!(here().await.shared_in && here().await.read_only);
    let contact = async |name: &str| {
        let contacts = core.list_contact_records(String::new(), 100).await.unwrap();
        contacts.into_iter().find(|contact| contact.name == name)
    };
    let ada = once(&core, shared, "contacts came", async || {
        contact("Ada").await
    })
    .await;
    assert!(ada.details.read_only);
    let own = core.list_calendars(Some(account)).await.unwrap();
    assert!(!own.iter().any(|calendar| calendar.shared_in), "{own:?}");

    // With the right to write only their own events, the user adds plain
    // ones. Cyrus takes no new event with that right alone.
    let own_events = ["mayUpdatePrivate", "mayRSVP", "mayWriteOwn"];
    if !owner.on_cyrus() {
        share_calendar(&own_events).await;
        let calendar = once(&core, shared, "events may be added", async || {
            Some(here().await).filter(|calendar| !calendar.read_only)
        })
        .await;
        assert!(calendar.plain_events_only);
        let meeting = new_event(&calendar, "Refused", 12, Some("zoe@example.test"));
        let refused = core.create_event(meeting).await.unwrap_err().to_string();
        assert!(refused.contains("permission to invite"), "{refused}");
        let lunch = new_event(&calendar, "Lunch", 13, None);
        core.create_event(lunch).await.unwrap();
        once(&core, shared, "a plain event went up", async || {
            owner.event("Lunch").await
        })
        .await;
        let lunch = titled(&core, shared, "Lunch").await.unwrap();
        assert!(lunch.editable, "{lunch:?}");
        core.update_event(UpdateEventArgs {
            event_id: lunch.id,
            summary: "Late lunch".into(),
            description: None,
            location: None,
            join_url: None,
            starts_at: lunch.starts_at + HOUR,
            ends_at: lunch.ends_at.map(|end| end + HOUR),
            all_day: false,
            attendees: Vec::new(),
            notify: false,
            occurrence: None,
            series: false,
        })
        .await
        .unwrap();
        once(&core, shared, "it was changed", async || {
            owner.event("Late lunch").await
        })
        .await;
        core.delete_event(lunch.id, false).await.unwrap();
        once(&core, shared, "it was deleted", async || {
            owner.event("Late lunch").await.is_none().then_some(())
        })
        .await;
    }

    // With the right to write all, meetings go up too, and are the owner's,
    // whom the user answers for.
    share_calendar(&[&own_events[..], &["mayWriteAll"]].concat()).await;
    let calendar_here = once(&core, shared, "meetings may be added", async || {
        Some(here().await).filter(|calendar| !calendar.read_only && !calendar.plain_events_only)
    })
    .await;
    meets_as_owner(&core, &calendar_here, &owner).await;
    // Guests are told in the mailbox's calendar as in the user's own. The
    // tests' Cyrus delivers no invitations.
    if !owner.on_cyrus() {
        let own = core.list_calendars(Some(account)).await.unwrap().remove(0);
        guest_hears(&core, &calendar_here, "Retro", &me).await;
        guest_hears(&core, &own, "Offsite", &owner).await;
    }

    // So do contacts, once their address book may be written to.
    owner
        .share(
            "AddressBook/set",
            &book,
            &me,
            json!({"mayRead": true, "mayWrite": true}),
        )
        .await;
    once(&core, shared, "contacts may be added", async || {
        let new = NewContactsFor {
            account_id: shared,
            shared_by: None,
        };
        core.contact_destination(new).await.unwrap()
    })
    .await;
    let mut grace = ada.clone();
    (grace.id, grace.name, grace.account_ids) = (0, "Grace".into(), vec![shared]);
    grace.details = Default::default();
    core.save_contact(grace).await.unwrap();
    once(&core, shared, "a contact went up", async || {
        (owner.contacts().await == ["Ada", "Grace"]).then_some(())
    })
    .await;

    // What is no longer shared leaves, and the mail stays.
    owner
        .share("Calendar/set", &calendar, &me, Value::Null)
        .await;
    owner
        .share("AddressBook/set", &book, &me, Value::Null)
        .await;
    once(&core, shared, "calendars and contacts left", async || {
        let left = offers().await == (false, false)
            && events_of(&core, shared).await.is_empty()
            && contact("Ada").await.is_none()
            && contact("Grace").await.is_none();
        left.then_some(())
    })
    .await;
    assert_eq!(shared_mailbox(&core, account).await, Some(shared));
    core.remove_account(account).await.unwrap();
}

/// A calendar that someone shares without their mail is listed by whose it
/// is, and syncs beside the user's own once they turn it on. It lets them do
/// what its owner lets them, comes along when they switch from CalDAV, and
/// goes once it is no longer shared. The accounts are those of the test above.
#[tokio::test]
#[ignore = "needs two disposable Stalwart or Cyrus accounts on loopback"]
async fn real_server_shares_a_calendar_without_mail() {
    let url = server();
    let (user, password) = (
        var("FLECTAR_CONTACTS_TEST_USER"),
        var("FLECTAR_CONTACTS_TEST_PASSWORD"),
    );
    let me = Person::sign_in(&url, &user, &password, None).await;
    let owner = Person::sign_in(
        &url,
        &var("FLECTAR_CONTACTS_TEST_OTHER_USER"),
        &var("FLECTAR_CONTACTS_TEST_OTHER_PASSWORD"),
        None,
    )
    .await;
    let calendar = owner
        .create("Calendar/set", json!({"name": "Planning"}))
        .await;
    for (title, hour, privacy) in [("Standup", 9, "public"), ("Dentist", 11, "private")] {
        let event = event(&calendar, title, hour, json!({"privacy": privacy}));
        owner.create("CalendarEvent/set", event).await;
    }

    let directory = tempfile::tempdir().unwrap();
    let (core, account) = jmap_account(&directory, &url, (&user, &password), None).await;
    core.resume_signed_in(account).await.unwrap();
    let calendars = async || core.list_calendars(Some(account)).await.unwrap();
    let theirs = async || {
        let calendars = calendars().await;
        calendars.into_iter().find(|calendar| calendar.shared_in)
    };
    once(&core, account, "the user's own came", async || {
        calendars().await.into_iter().next()
    })
    .await;
    assert!(theirs().await.is_none());

    // Whether it syncs is the server's to say until the user does.
    let share_calendar = async |rights: &[&str]| {
        let rights = calendar_rights(rights);
        owner.share("Calendar/set", &calendar, &me, rights).await;
    };
    share_calendar(&[]).await;
    let mut listed = core.jmap_calendars(account).await.unwrap().others;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let listed = listed.remove(0);
    eprintln!("the server calls them {:?}", listed.owner);
    let address = owner.calendar_address().await;
    let address = address.trim_start_matches("mailto:");
    assert_eq!(listed.owner.address.as_deref(), Some(address));
    let [planning] = &listed.calendars[..] else {
        panic!("{listed:?}");
    };
    assert_eq!((&planning.id, &*planning.name), (&calendar, "Planning"));
    assert!(planning.shared && !planning.may_write && !planning.may_delete);
    let on_at_first = owner.on_cyrus();
    assert_eq!(planning.is_subscribed, on_at_first);
    let there = listed.remote_account_id.clone();
    if !on_at_first {
        let id = calendar.clone();
        let subscribed = true;
        let turn_on = CalendarChange::Subscribe { id, subscribed };
        core.change_jmap_calendars(account, Some(&there), turn_on)
            .await
            .unwrap();
    }
    let here = once(&core, account, "their calendar came", async || {
        theirs().await
    })
    .await;
    assert_eq!(here.owner.as_ref(), Some(&listed.owner));
    assert!(here.read_only && !here.is_default, "{here:?}");

    // To be read alone, nothing can be changed, and what is private shows
    // its time.
    let standup = once(&core, account, "their events came", async || {
        event_in(&core, &here, "Standup").await
    })
    .await;
    assert!(!standup.editable && !standup.private);
    assert_eq!(standup.owner.as_ref(), Some(&listed.owner.name));
    let events = events_of(&core, account).await;
    let private = events.iter().find(|event| event.private).unwrap();
    assert_eq!(
        (&private.summary, private.starts_at),
        (&None, *DAY + 11 * HOUR)
    );

    // With the right to write all, the user keeps it for its owner.
    share_calendar(&["mayUpdatePrivate", "mayRSVP", "mayWriteOwn", "mayWriteAll"]).await;
    let here = once(&core, account, "meetings may be added", async || {
        let theirs = theirs().await;
        theirs.filter(|calendar| !calendar.read_only && !calendar.plain_events_only)
    })
    .await;
    meets_as_owner(&core, &here, &owner).await;
    // The tests' Cyrus delivers no invitations.
    if !owner.on_cyrus() {
        guest_hears(&core, &here, "Retro", &me).await;
    }

    // A CalDAV server lists it among the user's own, on or off. The switch
    // from there turns it on, and it looks as it did.
    core.connect_caldav(ConnectCaldavArgs {
        account_id: account,
        connection_id: None,
        url: format!("{url}/"),
        username: user.clone(),
        password: Some(password.clone()),
    })
    .await
    .unwrap();
    let over_caldav = once(&core, account, "it came over CalDAV", async || {
        let theirs = theirs().await;
        theirs.filter(|calendar| calendar.owner.is_none())
    })
    .await;
    once(&core, account, "with its events", async || {
        event_in(&core, &over_caldav, "Standup").await
    })
    .await;
    core.set_calendar_color(over_caldav.id, "#123456")
        .await
        .unwrap();
    if !on_at_first {
        let off = json!({"update": {&calendar: {"isSubscribed": false}}});
        me.call_in(&there, "Calendar/set", off).await;
    }
    core.use_jmap_calendars(account).await.unwrap();
    let here = once(&core, account, "it came back over JMAP", async || {
        let theirs = theirs().await;
        theirs.filter(|calendar| calendar.owner.is_some())
    })
    .await;
    assert_eq!(here.owner.as_ref(), Some(&listed.owner));
    assert_eq!(here.color.as_deref(), Some("#123456"));
    once(&core, account, "with its events", async || {
        event_in(&core, &here, "Standup").await
    })
    .await;

    // Its owner doesn't see the color the user chooses for it.
    let color_for = async |person: &Person| {
        let asked = json!({"ids": [&calendar]});
        let answer = person.call_in(&there, "Calendar/get", asked).await;
        let color = answer["list"][0]["color"].as_str();
        color.and_then(repo::jmap_calendars::color)
    };
    let owners = color_for(&owner).await;
    let chosen = core.set_calendar_color(here.id, "#0b8043").await.unwrap();
    assert_eq!(chosen.color.as_deref(), Some("#0b8043"));
    assert!(!chosen.color_here, "the server refused it");
    assert_eq!(color_for(&me).await, chosen.color);
    assert_eq!(color_for(&owner).await, owners);

    // What is no longer shared leaves.
    owner
        .share("Calendar/set", &calendar, &me, Value::Null)
        .await;
    once(&core, account, "their calendar left", async || {
        theirs().await.is_none().then_some(())
    })
    .await;
    assert!(titled(&core, account, "Standup").await.is_none());
    let listed = core.jmap_calendars(account).await.unwrap().others;
    assert!(listed.is_empty(), "{listed:?}");
    core.remove_account(account).await.unwrap();
}

/// An address book that someone shares without their mail is listed by whose
/// it is, and syncs beside the user's own once they turn it on. It lets them
/// do what its owner lets them, comes along when they switch from CardDAV and
/// when its owner's mailbox opens or goes, and goes once it is no longer
/// shared. The accounts are those of the test above.
#[tokio::test]
#[ignore = "needs two disposable Stalwart or Cyrus accounts on loopback"]
async fn real_server_shares_an_address_book_without_mail() {
    let url = server();
    let (user, password) = (
        var("FLECTAR_CONTACTS_TEST_USER"),
        var("FLECTAR_CONTACTS_TEST_PASSWORD"),
    );
    let me = Person::sign_in(&url, &user, &password, None).await;
    let owner = Person::sign_in(
        &url,
        &var("FLECTAR_CONTACTS_TEST_OTHER_USER"),
        &var("FLECTAR_CONTACTS_TEST_OTHER_PASSWORD"),
        None,
    )
    .await;
    let book = owner
        .create("AddressBook/set", json!({"name": "Suppliers"}))
        .await;
    let photo = base64::engine::general_purpose::STANDARD
        .decode(PHOTO)
        .unwrap();
    let uploaded = owner.0.upload(photo.clone(), "image/png").await.unwrap();
    let logo = json!({
        "@type": "Media", "kind": "photo", "mediaType": "image/png", "blobId": uploaded.blob_id()
    });
    let acme = json!({
        "kind": "org", "created": "2020-01-02T03:04:05Z", "media": {"m1": logo}
    });
    for (name, more) in [("Ada", json!({})), ("Acme", acme)] {
        let card = card(&book, name, more);
        owner.create("ContactCard/set", card).await;
    }

    let directory = tempfile::tempdir().unwrap();
    let (core, account) = jmap_account(&directory, &url, (&user, &password), None).await;
    core.resume_signed_in(account).await.unwrap();
    let list = async |of: Option<ContactsOf>| {
        core.list_contact_record_page(String::new(), of, false, false, None, 100)
            .await
            .unwrap()
    };
    let sharer = async || {
        let sharers = list(None).await.sharers;
        assert!(sharers.len() < 2, "{sharers:?}");
        sharers.into_iter().next()
    };
    let contact = async |name: &str| {
        let mut contacts = list(None).await.records.into_iter();
        contacts.find(|contact| contact.name == name)
    };
    once(&core, account, "the user's own came", async || {
        let offered = core.list_jmap_contacts().await.unwrap();
        offered.into_iter().find(|own| own.account_id == account)
    })
    .await;
    assert_eq!(sharer().await, None);

    // Whether it syncs is the server's to say until the user does. Cyrus
    // tells no address of whoever shares address books alone.
    let share = async |rights: Value| owner.share("AddressBook/set", &book, &me, rights).await;
    share(json!({"mayRead": true})).await;
    let mut listed = core.jmap_address_books(account).await.unwrap().others;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let listed = listed.remove(0);
    eprintln!("the server calls them {:?}", listed.owner);
    let address = (!owner.on_cyrus()).then(|| var("FLECTAR_CONTACTS_TEST_OTHER_USER"));
    assert_eq!(listed.owner.address, address);
    let [suppliers] = &listed.books[..] else {
        panic!("{listed:?}");
    };
    assert_eq!((&suppliers.id, &*suppliers.name), (&book, "Suppliers"));
    assert!(suppliers.shared && !suppliers.is_default, "{suppliers:?}");
    assert!(!suppliers.may_write && !suppliers.may_delete);
    let on_at_first = owner.on_cyrus();
    assert_eq!(suppliers.is_subscribed, on_at_first);
    let there = listed.remote_account_id.clone();
    if !on_at_first {
        let id = book.clone();
        let subscribed = true;
        let turn_on = AddressBookChange::Subscribe { id, subscribed };
        core.change_jmap_address_books(account, Some(there.clone()), turn_on)
            .await
            .unwrap();
    }

    // To be read alone, nothing can be changed, and nothing is the user's.
    let theirs = once(&core, account, "their contacts came", async || {
        sharer().await.filter(|theirs| theirs.count == 2)
    })
    .await;
    assert_eq!((&theirs.owner, theirs.account_id), (&listed.owner, account));
    let source = format!("Suppliers · {}", listed.owner.name);
    let ada = contact("Ada").await.unwrap();
    assert_eq!(ada.details.source.as_ref(), Some(&source));
    assert_eq!(ada.details.shared_by, Some(theirs.id));
    assert!(ada.details.read_only);
    let logo = contact("Acme").await.unwrap().details.photo_hash;
    let logo = core.contact_photo(logo.unwrap()).await.unwrap();
    assert_eq!(logo, Some(photo));
    let own = list(Some(ContactsOf::Account(account))).await.records;
    assert!(own.is_empty(), "{own:?}");
    let new = NewContactsFor {
        account_id: account,
        shared_by: Some(theirs.id),
    };
    let goes_to = async || core.contact_destination(new).await.unwrap();
    assert_ne!(goes_to().await.as_ref(), Some(&source));

    // With the right to write, what the user adds in it goes up, an edit
    // changes only what it says, and what they delete goes.
    share(json!({"mayRead": true, "mayWrite": true})).await;
    once(&core, account, "contacts may be added", async || {
        (goes_to().await.as_ref() == Some(&source)).then_some(())
    })
    .await;
    let mut grace = ada.clone();
    (grace.id, grace.name, grace.account_ids) = (0, "Grace".into(), vec![account]);
    grace.details = ContactDetails {
        shared_by: Some(theirs.id),
        ..ContactDetails::default()
    };
    core.save_contact(grace).await.unwrap();
    let zuse = format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:zuse@live.test\r\nKIND:org\r\nFN:Zuse\r\n\
         PHOTO:data:image/png;base64,{PHOTO}\r\nEND:VCARD\r\n"
    );
    core.import_contacts(zuse.into(), Some(new), ImportedDuplicates::Skip)
        .await
        .unwrap();
    let cards = once(&core, account, "contacts went up", async || {
        let cards = owner.cards().await;
        (cards.contains_key("Grace") && cards.contains_key("Zuse")).then_some(cards)
    })
    .await;
    assert_eq!(cards["Zuse"]["kind"], "org", "{:#}", cards["Zuse"]);
    assert!(cards["Zuse"]["media"].is_object(), "{:#}", cards["Zuse"]);
    assert_eq!(me.contacts().await, [""; 0]);
    let mut acme = once(&core, account, "they may be changed", async || {
        let acme = contact("Acme").await;
        acme.filter(|acme| !acme.details.read_only)
    })
    .await;
    acme.notes = "Pays late".into();
    core.save_contact(acme).await.unwrap();
    let after = once(&core, account, "an edit went up", async || {
        let acme = owner.cards().await.remove("Acme").unwrap();
        acme["notes"].is_object().then_some(acme)
    })
    .await;
    for kept in ["kind", "created", "uid"] {
        assert_eq!(after[kept], cards["Acme"][kept], "{after:#}");
    }
    assert!(after["media"].is_object(), "{after:#}");
    let grace = once(&core, account, "the server's came back", async || {
        let grace = contact("Grace").await;
        grace.filter(|grace| grace.details.sync == ContactSync::Synced)
    })
    .await;
    core.delete_contact(grace.id, grace.details.revision)
        .await
        .unwrap();
    once(&core, account, "a contact was deleted", async || {
        (owner.contacts().await == ["Acme", "Ada", "Zuse"]).then_some(())
    })
    .await;

    // A CardDAV server lists it among the user's own, on or off. The switch
    // from there turns it on, and what this device has of its contacts stays.
    let switch_from_carddav = async || {
        core.connect_carddav(ConnectCardDavArgs {
            account_id: account,
            url: format!("{url}/"),
            username: user.clone(),
            password: password.clone(),
        })
        .await
        .unwrap();
        let mut ada = once(&core, account, "they came over CardDAV", async || {
            let here = list(None).await;
            // A list read just as JMAP gives way may still have its contacts.
            let all = here.sharers.is_empty()
                && here.records.iter().all(|one| {
                    one.account_ids == [account]
                        && one.details.source.is_some()
                        && one.details.shared_by.is_none()
                });
            let mut contacts = here.records.into_iter();
            contacts.find(|one| all && one.name == "Ada")
        })
        .await;
        ada.is_favorite = true;
        core.save_contact(ada).await.unwrap();
        if !on_at_first {
            let off = json!({"update": {&book: {"isSubscribed": false}}});
            me.call_in(&there, "AddressBook/set", off).await;
        }
        core.use_jmap_contacts(account).await.unwrap();
    };
    switch_from_carddav().await;
    let theirs = once(&core, account, "they came back over JMAP", async || {
        sharer().await.filter(|theirs| theirs.count == 3)
    })
    .await;
    assert_eq!(theirs.owner, listed.owner);
    let names = async || {
        let contacts = list(None).await.records.into_iter();
        let mut names: Vec<String> = contacts.map(|contact| contact.name).collect();
        names.sort();
        names
    };
    assert_eq!(names().await, ["Acme", "Ada", "Zuse"]);
    let before = contact("Ada").await.unwrap();
    assert!(before.is_favorite);

    // Its owner's mailbox brings them itself while it is here, and does so
    // after such a switch too.
    owner.share_inbox(&me).await;
    let shared = once(&core, account, "their mailbox came", async || {
        shared_mailbox(&core, account).await
    })
    .await;
    eprintln!("it is {:?}", shared_ids(&core, account).await);
    let in_it = async |what: &str| {
        once(&core, account, what, async || {
            let ada = contact("Ada").await;
            ada.filter(|ada| ada.account_ids == [shared])
        })
        .await
    };
    let ada = in_it("their contacts went to it").await;
    assert_eq!(ada.details.shared_by, None);
    assert_eq!((ada.id, ada.is_favorite), (before.id, true));
    assert_eq!(sharer().await, None);
    switch_from_carddav().await;
    assert!(in_it("they came back to it").await.is_favorite);
    assert_eq!(names().await, ["Acme", "Ada", "Zuse"]);
    assert_eq!(sharer().await, None);
    core.remove_account(shared).await.unwrap();
    once(&core, account, "they came back without it", async || {
        sharer().await.filter(|theirs| theirs.count == 3)
    })
    .await;
    assert_eq!(names().await, ["Acme", "Ada", "Zuse"]);

    // What is no longer shared leaves.
    share(Value::Null).await;
    once(&core, account, "their contacts left", async || {
        sharer().await.is_none().then_some(())
    })
    .await;
    assert_eq!(names().await, [""; 0]);
    let listed = core.jmap_address_books(account).await.unwrap().others;
    assert!(listed.is_empty(), "{listed:?}");
    core.remove_account(account).await.unwrap();
}

/// A team's calendar comes with its mailbox, shows what a member adds from
/// another app at once, pushed, and has meetings in the team's name. So it
/// does beside the user's own once they remove the mailbox here. It needs a
/// disposable Stalwart whose user FLECTAR_CONTACTS_TEST_USER is a member of the
/// group at FLECTAR_SHARED_MAILBOX_TEST_ADDRESS.
#[tokio::test]
#[ignore = "needs a disposable Stalwart with a group on loopback"]
async fn real_server_pushes_a_teams_events() {
    let url = server();
    let (user, password, team) = (
        var("FLECTAR_CONTACTS_TEST_USER"),
        var("FLECTAR_CONTACTS_TEST_PASSWORD"),
        var("FLECTAR_SHARED_MAILBOX_TEST_ADDRESS"),
    );
    let directory = tempfile::tempdir().unwrap();
    let (core, account) = jmap_account(&directory, &url, (&user, &password), None).await;
    core.resume_signed_in(account).await.unwrap();
    let shared = once(&core, account, "the team's mailbox came", async || {
        shared_mailbox(&core, account).await
    })
    .await;
    let calendar = once(&core, shared, "its calendar came", async || {
        let calendars = core.list_calendars(Some(shared)).await.unwrap();
        calendars.into_iter().next()
    })
    .await;
    assert!(calendar.shared_in && !calendar.read_only && !calendar.plain_events_only);

    let (_, team_account) = shared_ids(&core, account).await.remove(0);
    let member = Person::sign_in(&url, &user, &password, team_account.as_deref()).await;
    let pushed = async |calendar: &Calendar, title: &str| {
        // Whatever the first syncs still had to do is done by now, and the
        // next check is minutes away.
        tokio::time::sleep(Duration::from_secs(5)).await;
        let added = event(&calendar.url, title, 9, json!({"privacy": "private"}));
        member.create("CalendarEvent/set", added).await;
        let added = Instant::now();
        loop {
            if let Some(event) = event_in(&core, calendar, title).await {
                eprintln!("{title} showed after {:?}", added.elapsed());
                return event;
            }
            assert!(
                added.elapsed() < Duration::from_secs(30),
                "{title} wasn't pushed"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let standup = pushed(&calendar, "Standup").await;
    // Its members see its private events in full.
    assert!(standup.editable && !standup.private);

    let review = new_event(&calendar, "Review", 14, Some("zoe@example.test"));
    core.create_event(review).await.unwrap();
    let there = once(&core, shared, "a meeting went up", async || {
        member.event("Review").await
    })
    .await;
    let organizer = there["organizerCalendarAddress"].as_str().unwrap();
    assert!(
        organizer.eq_ignore_ascii_case(&format!("mailto:{team}")),
        "{there:#}"
    );
    assert_eq!(there["isOrigin"], json!(true), "{there:#}");

    core.remove_account(shared).await.unwrap();
    let calendar = once(&core, account, "it came without its mailbox", async || {
        let calendars = core.list_calendars(Some(account)).await.unwrap();
        calendars
            .into_iter()
            .find(|calendar| calendar.owner.is_some() && calendar.last_synced_at.is_some())
    })
    .await;
    eprintln!("the server calls the team {:?}", calendar.owner);
    assert!(calendar.shared_in && !calendar.read_only && !calendar.plain_events_only);
    let owner = calendar.owner.as_ref().unwrap();
    assert_eq!(owner.address.as_deref(), Some(&*team));
    let retro = pushed(&calendar, "Retro").await;
    assert!(retro.editable && !retro.private);
    core.remove_account(account).await.unwrap();
}

/// A team's address book starts off. Once the user, a member, turns it on,
/// it shows what another app adds in it at once, pushed, though its mailbox
/// isn't here. It needs what the test above does.
#[tokio::test]
#[ignore = "needs a disposable Stalwart with a group on loopback"]
async fn real_server_pushes_a_teams_contacts() {
    let url = server();
    let (user, password, team) = (
        var("FLECTAR_CONTACTS_TEST_USER"),
        var("FLECTAR_CONTACTS_TEST_PASSWORD"),
        var("FLECTAR_SHARED_MAILBOX_TEST_ADDRESS"),
    );
    let directory = tempfile::tempdir().unwrap();
    let (core, account) = jmap_account(&directory, &url, (&user, &password), None).await;
    core.resume_signed_in(account).await.unwrap();
    let shared = once(&core, account, "the team's mailbox came", async || {
        shared_mailbox(&core, account).await
    })
    .await;
    core.remove_account(shared).await.unwrap();
    let theirs = once(&core, account, "the team's was listed", async || {
        let listed = core.jmap_address_books(account).await.ok()?;
        listed.others.into_iter().next()
    })
    .await;
    assert_eq!(theirs.owner.address.as_deref(), Some(&*team));
    let [book] = &theirs.books[..] else {
        panic!("{theirs:?}");
    };
    assert!(!book.is_subscribed && book.may_write, "{book:?}");
    let there = Some(theirs.remote_account_id.clone());
    let turn_on = AddressBookChange::Subscribe {
        id: book.id.clone(),
        subscribed: true,
    };
    core.change_jmap_address_books(account, there.clone(), turn_on)
        .await
        .unwrap();

    // Whatever the first syncs still had to do is done by then, and the next
    // check is minutes away.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let member = Person::sign_in(&url, &user, &password, there.as_deref()).await;
    let ada = card(&book.id, "Ada", json!({}));
    member.create("ContactCard/set", ada).await;
    let added = Instant::now();
    let ada = loop {
        let contacts = core.list_contact_records(String::new(), 100).await.unwrap();
        if let Some(ada) = contacts.into_iter().find(|contact| contact.name == "Ada") {
            break ada;
        }
        assert!(
            added.elapsed() < Duration::from_secs(30),
            "it wasn't pushed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    eprintln!("it showed after {:?}", added.elapsed());
    assert!(ada.details.shared_by.is_some() && !ada.details.read_only);
    core.remove_account(account).await.unwrap();
}
