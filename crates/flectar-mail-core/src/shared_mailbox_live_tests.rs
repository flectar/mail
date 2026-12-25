//! The calendars and address books of shared mailboxes against a real
//! Stalwart or Cyrus (#1294). Opt-in, as the other tests with one: each needs
//! disposable accounts of one on loopback, named by the environment, and
//! never runs in CI. Never point them at accounts that matter.

use super::tests::{jmap_account, shared_ids};
use super::*;
use crate::jmap::client::{self, Answer, ConnectedClient};
use serde_json::{Value, json};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const HOUR: i64 = 60 * 60_000;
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
    async fn call(&self, method: &str, mut arguments: Value) -> Value {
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
        arguments["accountId"] = json!(self.0.account_id);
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

    /// The names of the account's contacts.
    async fn contacts(&self) -> Vec<String> {
        let found = self.call("ContactCard/query", json!({})).await;
        let cards = json!({"ids": found["ids"]});
        let cards = self.call("ContactCard/get", cards).await;
        let name = |card: &Value| card["name"]["full"].as_str().unwrap_or_default().to_owned();
        let mut names: Vec<String> = cards["list"].as_array().unwrap().iter().map(name).collect();
        names.sort();
        names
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
    let address = owner.calendar_address().await;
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
    let ada = json!({
        "@type": "Card", "version": "1.0", "uid": "ada@live.test", "addressBookIds": {&book: true},
        "name": {"@type": "Name", "full": "Ada"},
        "emails": {"e1": {"@type": "EmailAddress", "address": "ada@example.test"}}
    });
    owner.create("ContactCard/set", ada).await;
    let mailboxes = owner.call("Mailbox/get", json!({"ids": null})).await;
    let mailboxes = mailboxes["list"].as_array().unwrap();
    let inbox = mailboxes
        .iter()
        .find(|mailbox| mailbox["role"] == "inbox")
        .unwrap();
    let inbox = inbox["id"].as_str().unwrap();
    owner
        .share("Mailbox/set", inbox, &me, json!({"mayReadItems": true}))
        .await;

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
    let calendar_rights = |rights: &[&str]| -> Value {
        ["mayReadFreeBusy", "mayReadItems"]
            .iter()
            .chain(rights)
            .map(|right| ((*right).to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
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
        core.change_jmap_address_books(shared, AddressBookChange::Subscribe { id, subscribed })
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
    let review = new_event(&calendar_here, "Review", 14, Some("zoe@example.test"));
    let review = core.create_event(review).await.unwrap();
    let organizer = address.trim_start_matches("mailto:");
    let by_owner = |event: &CalendarEvent| {
        let by = event.organizer.as_deref().unwrap_or_default();
        by.trim_start_matches("mailto:")
            .eq_ignore_ascii_case(organizer)
    };
    assert!(by_owner(&review), "{:?}", review.organizer);
    let there = once(&core, shared, "a meeting went up", async || {
        owner.event("Review").await
    })
    .await;
    let organizer_there = there["organizerCalendarAddress"].as_str().unwrap();
    assert!(organizer_there.eq_ignore_ascii_case(&address), "{there:#}");
    assert_eq!(there["isOrigin"], json!(true), "{there:#}");
    let review = titled(&core, shared, "Review").await.unwrap();
    assert!(review.editable && by_owner(&review), "{review:?}");
    // The server invites a meeting's guests, and tells them once it is
    // deleted here, in the mailbox's calendar as in the user's own. The
    // tests' Cyrus delivers no invitations.
    if !owner.on_cyrus() {
        let own = core.list_calendars(Some(account)).await.unwrap().remove(0);
        for (calendar, title, guest) in [(&calendar_here, "Retro", &me), (&own, "Offsite", &owner)]
        {
            let address = guest.calendar_address().await;
            let address = address.trim_start_matches("mailto:");
            let meeting = new_event(calendar, title, 17, Some(address));
            core.create_event(meeting).await.unwrap();
            once(
                &core,
                calendar.account_id,
                "a guest was invited",
                async || guest.event(title).await,
            )
            .await;
            let meeting = titled(&core, calendar.account_id, title).await.unwrap();
            core.delete_event(meeting.id, false).await.unwrap();
            once(&core, calendar.account_id, "it was cancelled", async || {
                let left = guest.event(title).await;
                left.is_none_or(|event| event["status"] == "cancelled")
                    .then_some(())
            })
            .await;
        }
    }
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
    let kickoff = event(&calendar, "Kickoff", 16, kickoff);
    owner.create("CalendarEvent/set", kickoff).await;
    let kickoff = once(&core, shared, "an invitation came", async || {
        titled(&core, shared, "Kickoff").await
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
    once(&core, shared, "the owner has accepted", async || {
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
        core.contact_destination(shared).await.unwrap()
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

/// A team's calendar comes with its mailbox, shows what a member adds from
/// another app at once, pushed, and has meetings in the team's name. It needs a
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

    // Whatever its first syncs still had to do is done by now, and the next
    // check is minutes away.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let (_, team_account) = shared_ids(&core, account).await.remove(0);
    let member = Person::sign_in(&url, &user, &password, team_account.as_deref()).await;
    let standup = event(&calendar.url, "Standup", 9, json!({"privacy": "private"}));
    member.create("CalendarEvent/set", standup).await;
    let added = Instant::now();
    let standup = loop {
        if let Some(standup) = titled(&core, shared, "Standup").await {
            break standup;
        }
        assert!(
            added.elapsed() < Duration::from_secs(30),
            "it wasn't pushed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    eprintln!("the team's event showed after {:?}", added.elapsed());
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
    core.remove_account(account).await.unwrap();
}
