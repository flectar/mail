//! A mailbox for the fake Exchange server, which answers what the sync asks
//! (#809): the well-known folders' ids, the folder tree's changes, folders'
//! properties and unread counts, each folder's item changes in pages, and
//! items' properties and MIME content. Sync states name how far the log of
//! changes was read, so a test changes the mailbox and the next sync reads
//! those changes.
//!
//! Calendar items answer with the properties a test gives them, as EWS
//! writes them.
//!
//! It takes the changes the app makes too: items marked read or flagged,
//! moved, deleted, found, sent and saved, read receipts taken back, and
//! folders made, renamed and deleted. A test can have it turn a request
//! down or hang up on one.
//!
//! It keeps streaming subscriptions to its events as Exchange does. A test's
//! changes queue events for each, which go out on the connection open for
//! its events, and a test can send status events, end connections or drop
//! subscriptions.

use super::test_server::{Answer, Chunk, Reply};
use super::xml::{self, Element};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// The global id of a meeting without the date of an occurrence, as
/// PidLidCleanGlobalObjectId has it ([MS-OXOCAL] 2.2.1.28): one made in
/// Exchange, or one carrying the UID `vcal` of an invitation from outside.
pub(crate) fn meeting_id(vcal: Option<&str>) -> Vec<u8> {
    let mut id = vec![
        0x04, 0x00, 0x00, 0x00, 0x82, 0x00, 0xE0, 0x00, 0x74, 0xC5, 0xB7, 0x10, 0x1A, 0x82, 0xE0,
        0x08,
    ];
    // No date, then when it was made, then eight reserved bytes.
    id.extend([0; 4]);
    id.extend([0x10, 0x9C, 0x3E, 0x5E, 0x7A, 0x64, 0xDB, 0x01]);
    id.extend([0; 8]);
    let data = match vcal {
        Some(uid) => [
            b"vCal-Uid\x01\x00\x00\x00".as_slice(),
            uid.as_bytes(),
            b"\x00".as_slice(),
        ]
        .concat(),
        None => (1..=16).collect(),
    };
    id.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    id.extend(data);
    id
}

/// When a clock changes each year, on a Sunday: the month, which Sunday in
/// it (-1 for the last), and the time on the clock.
pub(crate) type SundayChange<'a> = (u32, i32, &'a str);

/// The time zone of an event that Exchange knows by its rules alone, as
/// for one a phone sent over ActiveSync: how far its clock is from UTC,
/// counted from the clock, and for one with daylight saving time, how far
/// it is then, and when that starts and ends.
pub(crate) fn zone_by_rules(
    standard: &str,
    daylight: Option<(&str, [SundayChange<'_>; 2])>,
) -> String {
    let id = |name: &str| format!("trule:Microsoft/Registry/Customized Time Zone/1-{name}");
    let period = |name: &str, bias: &str| {
        format!(
            r#"<t:Period Bias="{bias}" Name="{name}" Id="{}"/>"#,
            id(name)
        )
    };
    let to = |name: &str| format!(r#"<t:To Kind="Period">{}</t:To>"#, id(name));
    let change = |name: &str, (month, week, time): SundayChange<'_>| {
        format!(
            concat!(
                "<t:RecurringDayTransition>{}<t:TimeOffset>{}</t:TimeOffset>",
                "<t:Month>{}</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek>",
                "<t:Occurrence>{}</t:Occurrence></t:RecurringDayTransition>",
            ),
            to(name),
            time,
            month,
            week
        )
    };
    let (periods, changes) = match daylight {
        Some((daylight, [starts, ends])) => (
            period("Standard", standard) + &period("Daylight", daylight),
            change("Daylight", starts) + &change("Standard", ends),
        ),
        None => (
            period("Standard", standard),
            format!("<t:Transition>{}</t:Transition>", to("Standard")),
        ),
    };
    format!(
        concat!(
            r#"<t:StartTimeZone Name="" Id="Customized Time Zone">"#,
            "<t:Periods>{}</t:Periods><t:TransitionsGroups>",
            r#"<t:TransitionsGroup Id="0">{}</t:TransitionsGroup></t:TransitionsGroups>"#,
            r#"<t:Transitions><t:Transition><t:To Kind="Group">0</t:To></t:Transition>"#,
            "</t:Transitions></t:StartTimeZone>",
        ),
        periods, changes
    )
}

/// When the mailbox received something `days` ago, as EWS writes it.
pub(crate) fn ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A folder of the mailbox.
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    pub(crate) id: String,
    pub(crate) parent: String,
    pub(crate) name: String,
    /// The element it comes as: `Folder`, or `CalendarFolder` and the like.
    pub(crate) element: &'static str,
    pub(crate) class: &'static str,
    pub(crate) hidden: bool,
}

/// An item of the mailbox.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) folder: String,
    /// The element it comes as: `Message`, `PostItem`, `Item` or another.
    pub(crate) element: &'static str,
    /// The element its changes come as, when not `element`.
    pub(crate) listed_as: Option<&'static str>,
    pub(crate) subject: String,
    pub(crate) from: String,
    /// When the mailbox received it, as EWS writes it.
    pub(crate) received: String,
    pub(crate) is_read: bool,
    pub(crate) is_draft: bool,
    pub(crate) flagged: bool,
    pub(crate) message_id: String,
    pub(crate) mime: String,
    /// Renewed by each change, as the server's change key is.
    pub(crate) version: u32,
    /// Its PidTagMessageFlags, which come when asked for when set.
    pub(crate) message_flags: Option<u32>,
    /// The value of its PidTagFlagStatus, which a flag set by its property
    /// has.
    pub(crate) flag_status: Option<String>,
    /// Whether it came through transport, so that the header block it came
    /// with is kept with it.
    pub(crate) delivered: bool,
    /// The properties it answers with in place of a message's, as EWS
    /// writes them, as a calendar item's.
    pub(crate) properties: Option<String>,
}

impl Item {
    /// A message from Ana, read or not, received `received`.
    pub(crate) fn message(id: &str, folder: &str, subject: &str, received: &str) -> Self {
        let message_id = format!("<{id}@example.test>");
        Self {
            id: id.into(),
            folder: folder.into(),
            element: "Message",
            listed_as: None,
            subject: subject.into(),
            from: "ana@example.test".into(),
            received: received.into(),
            is_read: false,
            is_draft: false,
            flagged: false,
            mime: format!(
                "From: Ana <ana@example.test>\r\nTo: me@example.test\r\nSubject: {subject}\r\n\
                 Message-ID: {message_id}\r\nDate: Mon, 7 Dec 2026 10:00:00 +0000\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\nAbout {subject}.\r\n"
            ),
            message_id,
            version: 1,
            message_flags: None,
            flag_status: None,
            delivered: false,
            properties: None,
        }
    }

    /// A calendar item in the folder `folder`, which answers with
    /// `properties` and changes with its change key.
    pub(crate) fn event(id: &str, folder: &str, properties: &str) -> Self {
        Self {
            element: "CalendarItem",
            mime: String::new(),
            properties: Some(properties.to_owned()),
            ..Self::message(id, folder, "", STAMP)
        }
    }

    pub(crate) fn size(&self) -> usize {
        self.mime.len()
    }

    /// Its change key.
    pub(crate) fn key(&self) -> String {
        format!("k{}", self.version)
    }

    /// Whether its sender asked for a read receipt that wasn't answered.
    pub(crate) fn receipt_pending(&self) -> bool {
        self.message_flags
            .is_some_and(|flags| flags & NOTIFY_READ != 0)
    }

    /// The element its changes come as.
    fn listed(&self) -> &'static str {
        self.listed_as.unwrap_or(self.element)
    }
}

#[derive(Clone, Debug)]
enum Change {
    Created(String),
    Updated(String),
    Deleted(String),
    Read(String, bool),
}

/// mfNotifyRead of PidTagMessageFlags.
pub(crate) const NOTIFY_READ: u32 = 0x0100;
/// mfSubmitted.
pub(crate) const SUBMITTED: u32 = 0x0004;

/// A message the mailbox sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sent {
    pub(crate) mime: String,
    /// The addresses given beside the message, as Bcc.
    pub(crate) bcc: Vec<String>,
    /// The message class the request named, as a read receipt's.
    pub(crate) class: Option<String>,
    /// Whether a copy went to Sent Items.
    pub(crate) saved: bool,
}

#[derive(Debug, Default)]
struct State {
    folders: Vec<Folder>,
    items: Vec<Item>,
    /// The ids of the well-known folders, by name.
    distinguished: HashMap<String, String>,
    folder_log: Vec<Change>,
    item_logs: HashMap<String, Vec<Change>>,
    /// How often mail in a folder changed, as the seconds of the time of its
    /// last change, and how many messages were deleted from it. A message
    /// marked read or unread is in neither: the protocol gives that a change
    /// number of its own and doesn't say that the time moves.
    values: HashMap<String, (u32, u32)>,
    /// The time of a folder's last change stands still.
    clock_stands: bool,
    /// The server doesn't know that time.
    clockless: bool,
    /// It doesn't tell how many messages were deleted.
    deletions_untold: bool,
    /// Sync states from before the last [`Mailbox::forget_states`] are
    /// turned down.
    epoch: u32,
    /// The most changes a page of item changes holds.
    page: usize,
    /// Each request's operation, as `SyncFolderItems`, and its body.
    requests: Vec<(String, String)>,
    /// Updates must name items' current change keys.
    keys_required: bool,
    /// Saving a message with when it was received is turned down.
    delivery_time_refused: bool,
    /// Requests to turn down, by operation, with the response code.
    refusals: Vec<(String, String)>,
    /// Items whose next change is turned down, with the response code and
    /// whether the server stops there.
    refused_items: Vec<(String, String, bool)>,
    /// The server stopped at an item of the current request.
    stopped: bool,
    /// The items that can't be read, by their ids.
    damaged: HashMap<String, Damage>,
    /// Requests to hang up on, by operation, once read.
    hang_ups: Vec<String>,
    /// Requests whose answer never arrives, by operation.
    lost_answers: Vec<String>,
    /// The operations that a gateway answers in the server's place.
    away: Vec<String>,
    /// The server fails over requests that hold one of these, without a word.
    failing: Vec<String>,
    sent: Vec<Sent>,
    /// The read receipts the server sent itself, by item.
    receipts: Vec<String>,
    /// The items whose read receipts were taken back.
    suppressed: Vec<String>,
    /// The items and folders deleted, with how.
    deletions: Vec<(String, String)>,
    /// The ids given out so far.
    made: u32,
    /// Streaming subscriptions to the mailbox's events, by id.
    subscriptions: HashMap<String, Subscription>,
    /// The subscriptions made so far.
    subscribed: u32,
    /// Nothing goes out on connections for events, as behind a proxy that
    /// holds the answer back.
    held_back: bool,
}

/// What is wrong with an item that can't be read.
#[derive(Debug)]
struct Damage {
    /// The response code that turns down reading it. Without one, the server
    /// fails every request that asks for it.
    code: Option<String>,
    /// The property it can't be read with, when it reads fine without.
    property: Option<String>,
    /// The server doesn't get to the items after it.
    stops: bool,
}

/// A streaming subscription to the mailbox's events.
#[derive(Debug, Default)]
struct Subscription {
    /// Events waiting to go out.
    waiting: Vec<String>,
    /// The connection open for its events.
    stream: Option<mpsc::UnboundedSender<Chunk>>,
}

/// The cookie that keeps requests on the Mailbox server a subscription is
/// on.
pub(crate) const AFFINITY_COOKIE: &str = "X-BackEndOverrideCookie";

/// When every event happened, as far as the mailbox says.
const STAMP: &str = "2026-12-19T09:00:00Z";

/// A mailbox the fake server answers from, shared with the test.
#[derive(Clone, Debug)]
pub(crate) struct Mailbox(Arc<Mutex<State>>);

/// The root of the folders the user sees.
pub(crate) const ROOT: &str = "root";

impl Mailbox {
    /// A mailbox with the root, the Inbox, Sent Items, Drafts, Deleted
    /// Items and Junk Email, as Exchange makes them, and a calendar.
    pub(crate) fn new() -> Self {
        let mailbox = Self(Arc::new(Mutex::new(State {
            page: 512,
            ..State::default()
        })));
        for (name, id, display) in [
            ("inbox", "f-inbox", "Inbox"),
            ("sentitems", "f-sent", "Sent Items"),
            ("drafts", "f-drafts", "Drafts"),
            ("deleteditems", "f-deleted", "Deleted Items"),
            ("junkemail", "f-junk", "Junk Email"),
        ] {
            mailbox.add_folder(id, ROOT, display);
            mailbox.name(name, id);
        }
        mailbox.name("msgfolderroot", ROOT);
        mailbox.add_folder_as(
            "f-calendar",
            ROOT,
            "Calendar",
            "CalendarFolder",
            "IPF.Appointment",
        );
        mailbox.name("calendar", "f-calendar");
        mailbox
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// Gives the well-known folder `name` the id `id`.
    pub(crate) fn name(&self, name: &str, id: &str) {
        self.state().distinguished.insert(name.into(), id.into());
    }

    pub(crate) fn add_folder(&self, id: &str, parent: &str, name: &str) {
        self.add_folder_as(id, parent, name, "Folder", "IPF.Note");
    }

    pub(crate) fn add_folder_as(
        &self,
        id: &str,
        parent: &str,
        name: &str,
        element: &'static str,
        class: &'static str,
    ) {
        let mut state = self.state();
        state.folders.push(Folder {
            id: id.into(),
            parent: parent.into(),
            name: name.into(),
            element,
            class,
            hidden: false,
        });
        state.folder_log.push(Change::Created(id.into()));
        state.notify(vec![folder_event("CreatedEvent", id, parent, None)]);
    }

    /// Changes the folder `id` with `change`.
    pub(crate) fn change_folder(&self, id: &str, change: impl FnOnce(&mut Folder)) {
        let mut state = self.state();
        let folder = state
            .folders
            .iter_mut()
            .find(|folder| folder.id == id)
            .unwrap();
        change(folder);
        state.folder_log.push(Change::Updated(id.into()));
        let counts = state.counts_event(id);
        state.notify(vec![counts]);
    }

    /// Deletes the folder `id`, with its items.
    pub(crate) fn delete_folder(&self, id: &str) {
        let mut state = self.state();
        let parent = state.parent_of(id);
        state.folders.retain(|folder| folder.id != id);
        state.items.retain(|item| item.folder != id);
        state.item_logs.remove(id);
        state.folder_log.push(Change::Deleted(id.into()));
        state.notify(vec![folder_event("DeletedEvent", id, &parent, None)]);
    }

    /// Delivers `item`, as new mail.
    pub(crate) fn add_item(&self, item: Item) {
        let mut state = self.state();
        let (folder, id) = (item.folder.clone(), item.id.clone());
        state.insert_item(item);
        let counts = state.counts_event(&folder);
        state.notify(vec![
            item_event("CreatedEvent", &id, &folder),
            item_event("NewMailEvent", &id, &folder),
            counts,
        ]);
    }

    /// Changes the item `id` with `change`, as an update.
    pub(crate) fn change_item(&self, id: &str, change: impl FnOnce(&mut Item)) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        change(item);
        item.version += 1;
        let folder = item.folder.clone();
        state.log(&folder, Change::Updated(id.into()));
        let counts = state.counts_event(&folder);
        state.notify(vec![item_event("ModifiedEvent", id, &folder), counts]);
    }

    /// Marks the item `id` read or unread.
    pub(crate) fn set_read(&self, id: &str, read: bool) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        item.is_read = read;
        item.version += 1;
        let folder = item.folder.clone();
        state.log(&folder, Change::Read(id.into(), read));
        let counts = state.counts_event(&folder);
        state.notify(vec![item_event("ModifiedEvent", id, &folder), counts]);
    }

    pub(crate) fn delete_item(&self, id: &str) {
        let mut state = self.state();
        let item = state.remove_item(id);
        let counts = state.counts_event(&item.folder);
        state.notify(vec![item_event("DeletedEvent", id, &item.folder), counts]);
    }

    /// Moves the item `id` to `folder` keeping its id, which the folder it
    /// was in reads as an update.
    pub(crate) fn relocate_item(&self, id: &str, folder: &str) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        let from = std::mem::replace(&mut item.folder, folder.into());
        state.log(&from, Change::Updated(id.into()));
        let counts = [state.counts_event(&from), state.counts_event(folder)];
        state.notify([vec![moved_event(id, folder, id, &from)], counts.to_vec()].concat());
    }

    /// Moves the item `id` to `folder`, where it gets the id `new_id`, as
    /// Exchange gives a moved item a new id.
    pub(crate) fn move_item(&self, id: &str, folder: &str, new_id: &str) {
        let mut state = self.state();
        let mut item = state.remove_item(id);
        let from = std::mem::replace(&mut item.folder, folder.into());
        item.id = new_id.into();
        state.insert_item(item);
        let counts = [state.counts_event(&from), state.counts_event(folder)];
        state.notify(
            [
                vec![moved_event(new_id, folder, id, &from)],
                counts.to_vec(),
            ]
            .concat(),
        );
    }

    /// Turns down every sync state given out so far, as a server does
    /// after a mailbox moves.
    pub(crate) fn forget_states(&self) {
        self.state().epoch += 1;
    }

    /// The time of a folder's last change stands still from now on.
    pub(crate) fn stop_clock(&self) {
        self.state().clock_stands = true;
    }

    /// The server doesn't tell how many messages were deleted from a folder.
    pub(crate) fn hide_deletions(&self) {
        self.state().deletions_untold = true;
    }

    /// The server doesn't know when mail in a folder last changed.
    pub(crate) fn lose_clock(&self) {
        self.state().clockless = true;
    }

    /// Pages of item changes hold at most `page` changes.
    pub(crate) fn set_page(&self, page: usize) {
        self.state().page = page;
    }

    /// The operations asked for so far, as `GetItem`.
    pub(crate) fn operations(&self) -> Vec<String> {
        self.state()
            .requests
            .iter()
            .map(|(operation, _)| operation.clone())
            .collect()
    }

    /// The bodies of the requests for `operation` so far.
    pub(crate) fn requests(&self, operation: &str) -> Vec<String> {
        self.state()
            .requests
            .iter()
            .filter(|(name, _)| name == operation)
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// The item `id`, as the mailbox has it now.
    pub(crate) fn item(&self, id: &str) -> Option<Item> {
        self.state()
            .items
            .iter()
            .find(|item| item.id == id)
            .cloned()
    }

    /// The items of the folder `folder`.
    pub(crate) fn items_in(&self, folder: &str) -> Vec<Item> {
        self.state()
            .items
            .iter()
            .filter(|item| item.folder == folder)
            .cloned()
            .collect()
    }

    /// The folder `id`, as the mailbox has it now.
    pub(crate) fn folder(&self, id: &str) -> Option<Folder> {
        self.state()
            .folders
            .iter()
            .find(|folder| folder.id == id)
            .cloned()
    }

    /// The folders named `name`.
    pub(crate) fn folders_named(&self, name: &str) -> Vec<Folder> {
        self.state()
            .folders
            .iter()
            .filter(|folder| folder.name == name)
            .cloned()
            .collect()
    }

    /// Updates must name the items' current change keys, as some servers
    /// want.
    pub(crate) fn require_change_keys(&self) {
        self.state().keys_required = true;
    }

    /// Saving a message with when it was received is turned down, as by a
    /// server that won't let a client set it.
    pub(crate) fn refuse_delivery_times(&self) {
        self.state().delivery_time_refused = true;
    }

    /// Turns down the next request for `operation` with `code`.
    pub(crate) fn refuse(&self, operation: &str, code: &str) {
        self.state().refusals.push((operation.into(), code.into()));
    }

    /// Turns down the next change to the item `id` with `code`, which may
    /// have the server's words after it, as in "ErrorItemSave: It is locked.".
    pub(crate) fn refuse_item(&self, id: &str, code: &str) {
        let refused = (id.into(), code.into(), false);
        self.state().refused_items.push(refused);
    }

    /// Turns down the next change to the item `id` with `code`, and doesn't
    /// get to those after it.
    pub(crate) fn stop_at(&self, id: &str, code: &str) {
        let refused = (id.into(), code.into(), true);
        self.state().refused_items.push(refused);
    }

    /// Turns down reading the item `id` with `code` from now on, or fails
    /// every request that asks for it when there is none.
    pub(crate) fn damage_item(&self, id: &str, code: Option<&str>) {
        self.damage(id, None, code, false);
    }

    /// The same for the item `id` with `property`, as `item:Body`, without
    /// which it reads fine.
    pub(crate) fn damage_property(&self, id: &str, property: &str, code: Option<&str>) {
        self.damage(id, Some(property), code, false);
    }

    /// Turns down reading the item `id` with `code` from now on, and doesn't
    /// get to those after it.
    pub(crate) fn stop_reading_at(&self, id: &str, code: &str) {
        self.damage(id, None, Some(code), true);
    }

    fn damage(&self, id: &str, property: Option<&str>, code: Option<&str>, stops: bool) {
        let damage = Damage {
            code: code.map(str::to_owned),
            property: property.map(str::to_owned),
            stops,
        };
        self.state().damaged.insert(id.into(), damage);
    }

    /// The item `id` reads fine again.
    pub(crate) fn mend_item(&self, id: &str) {
        self.state().damaged.remove(id);
    }

    /// Hangs up on the next request for `operation` once it's read.
    pub(crate) fn hang_up_on(&self, operation: &str) {
        self.state().hang_ups.push(operation.into());
    }

    /// Carries out the next request for `operation`, and hangs up instead of
    /// answering it.
    pub(crate) fn lose_answer_to(&self, operation: &str) {
        self.state().lost_answers.push(operation.into());
    }

    /// The server is away for `operations`, and its gateway says so, until
    /// this is called again.
    pub(crate) fn go_away_for(&self, operations: &[&str]) {
        self.state().away = operations.iter().map(|name| name.to_string()).collect();
    }

    /// The server answers 500 and no more to requests that hold `text`.
    pub(crate) fn fail_over(&self, text: &str) {
        self.state().failing.push(text.into());
    }

    /// What the mailbox sent.
    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.state().sent.clone()
    }

    /// The items whose read receipts the server sent by itself.
    pub(crate) fn receipts_sent(&self) -> Vec<String> {
        self.state().receipts.clone()
    }

    /// The items whose read receipts were taken back.
    pub(crate) fn suppressed(&self) -> Vec<String> {
        self.state().suppressed.clone()
    }

    /// The items and folders deleted, with how.
    pub(crate) fn deletions(&self) -> Vec<(String, String)> {
        self.state().deletions.clone()
    }

    /// The streaming subscriptions the mailbox keeps, by id.
    pub(crate) fn subscriptions(&self) -> Vec<String> {
        let mut ids = self
            .state()
            .subscriptions
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    /// How many connections for events are open.
    pub(crate) fn streams(&self) -> usize {
        self.state()
            .subscriptions
            .values()
            .filter(|subscription| {
                subscription
                    .stream
                    .as_ref()
                    .is_some_and(|stream| !stream.is_closed())
            })
            .count()
    }

    /// Sends a status event on each connection for events, as Exchange does
    /// while nothing happens.
    pub(crate) fn heartbeat(&self) {
        let status = "<t:StatusEvent><t:Watermark>AQAAAA==</t:Watermark></t:StatusEvent>";
        for (id, subscription) in &self.state().subscriptions {
            if let Some(stream) = &subscription.stream {
                let _ = stream.send(Chunk::Data(notification(id, status)));
            }
        }
    }

    /// Ends each connection for events, as Exchange does once its time is
    /// up.
    pub(crate) fn close_streams(&self) {
        self.end_streams(Some(&streamed(&success(
            "GetStreamingEvents",
            "<m:ConnectionStatus>Closed</m:ConnectionStatus>",
        ))));
    }

    /// Drops each connection for events without a word.
    pub(crate) fn hang_up_streams(&self) {
        self.end_streams(None);
    }

    /// Tells each connection for events that events were lost, and ends it.
    pub(crate) fn miss_events(&self) {
        self.end_streams(Some(&streamed(&streaming_error(
            "ErrorMissedNotificationEvents",
        ))));
    }

    /// Lets nothing out on connections for events from now on, as a proxy
    /// that holds the answer back until it ends.
    pub(crate) fn hold_back_streams(&self) {
        self.state().held_back = true;
    }

    /// Forgets every subscription and drops their connections, as a server
    /// that restarted.
    pub(crate) fn drop_subscriptions(&self) {
        self.hang_up_streams();
        self.state().subscriptions.clear();
    }

    /// Sends `last` on each connection for events and ends it, or drops it
    /// without a word.
    fn end_streams(&self, last: Option<&str>) {
        let mut state = self.state();
        for subscription in state.subscriptions.values_mut() {
            let Some(stream) = subscription.stream.take() else {
                continue;
            };
            match last {
                Some(last) => {
                    let _ = stream.send(Chunk::Data(last.to_owned()));
                    let _ = stream.send(Chunk::End);
                }
                None => {
                    let _ = stream.send(Chunk::HangUp);
                }
            }
        }
    }

    /// The fake server's answer to a request.
    pub(crate) fn answer(&self) -> Answer {
        let mailbox = self.clone();
        Arc::new(move |body| mailbox.reply(body))
    }

    fn reply(&self, body: &str) -> Reply {
        let envelope = xml::parse(body).expect("a SOAP request");
        let operation = envelope
            .child("Body")
            .and_then(|body| body.children.first())
            .expect("an operation")
            .clone();
        let mut state = self.state();
        state
            .requests
            .push((operation.name.clone(), body.to_owned()));
        if state.away.contains(&operation.name) {
            return Reply::new(503, "");
        }
        if state.failing.iter().any(|text| body.contains(text)) {
            return Reply::new(500, "");
        }
        if let Some(index) = state
            .hang_ups
            .iter()
            .position(|name| *name == operation.name)
        {
            state.hang_ups.remove(index);
            return Reply::hang_up();
        }
        if let Some(index) = state
            .refusals
            .iter()
            .position(|(name, _)| *name == operation.name)
        {
            let (_, code) = state.refusals.remove(index);
            let messages = (0..requests_in(&operation))
                .map(|_| refused(&operation.name, &code))
                .collect::<String>();
            return Reply::new(200, &envelope_of(&operation.name, &messages));
        }
        state.stopped = false;
        let messages = match operation.name.as_str() {
            "Subscribe" => return state.subscribe(&operation),
            "GetStreamingEvents" => return state.stream_events(&operation),
            "Unsubscribe" => vec![state.unsubscribe(&operation)],
            "GetFolder" => state.get_folder(&operation),
            "SyncFolderHierarchy" => vec![state.sync_hierarchy(&operation)],
            "SyncFolderItems" => vec![state.sync_items(&operation)],
            "GetItem" => match state.get_item(&operation) {
                Some(messages) => messages,
                None => return Reply::new(500, FAULT),
            },
            "UpdateItem" => state.update_items(&operation),
            "MoveItem" => state.move_items(&operation),
            "DeleteItem" => state.delete_items(&operation),
            "EmptyFolder" => vec![state.empty_folder(&operation)],
            "FindItem" => vec![state.find_items(&operation)],
            "CreateItem" => state.create_items(&operation),
            "CreateFolder" => vec![state.create_folder(&operation)],
            "UpdateFolder" => vec![state.update_folder(&operation)],
            "DeleteFolder" => vec![state.delete_folder(&operation)],
            other => panic!("the fake mailbox doesn't answer {other}"),
        };
        let mut lost = state.lost_answers.iter();
        if let Some(index) = lost.position(|name| *name == operation.name) {
            state.lost_answers.remove(index);
            return Reply::hang_up();
        }
        Reply::new(200, &envelope_of(&operation.name, &messages.concat()))
    }
}

/// How many response messages a request gets: one for each thing it names.
fn requests_in(operation: &Element) -> usize {
    let count = |container: &str| operation.child(container).map(|items| items.children.len());
    match operation.name.as_str() {
        "UpdateItem" => count("ItemChanges"),
        "MoveItem" | "DeleteItem" | "GetItem" => count("ItemIds"),
        "GetFolder" | "DeleteFolder" | "EmptyFolder" => count("FolderIds"),
        "CreateItem" => count("Items"),
        _ => None,
    }
    .unwrap_or(1)
}

/// A header field of `mime`.
fn header_of(mime: &str, name: &str) -> Option<String> {
    mime.lines()
        .map(|line| line.trim_end_matches('\r'))
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (field, value) = line.split_once(':')?;
            field
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
}

/// Whether `item` meets the FindItem restriction `restriction`.
fn meets(item: &Item, restriction: &Element) -> bool {
    let compared = || {
        let field = restriction
            .child("FieldURI")
            .and_then(|uri| uri.attribute("FieldURI"))
            .expect("a field");
        let value = restriction
            .grandchild("FieldURIOrConstant", "Constant")
            .and_then(|constant| constant.attribute("Value"))
            .expect("a constant")
            .to_owned();
        let actual = match field {
            "message:IsRead" => item.is_read.to_string(),
            "message:InternetMessageId" => item.message_id.clone(),
            "item:DateTimeReceived" => item.received.clone(),
            other => panic!("the fake mailbox doesn't find by {other}"),
        };
        (actual, value)
    };
    match restriction.name.as_str() {
        "And" => restriction
            .children
            .iter()
            .all(|restriction| meets(item, restriction)),
        "IsEqualTo" => {
            let (actual, value) = compared();
            actual == value
        }
        // Times as EWS writes them compare as text.
        "IsLessThan" => {
            let (actual, value) = compared();
            actual < value
        }
        other => panic!("the fake mailbox doesn't find with {other}"),
    }
}

impl State {
    /// A new id, starting with `prefix`.
    fn new_id(&mut self, prefix: &str) -> String {
        self.made += 1;
        format!("{prefix}-{}", self.made)
    }

    fn insert_item(&mut self, item: Item) {
        let (folder, id) = (item.folder.clone(), item.id.clone());
        self.items.push(item);
        self.log(&folder, Change::Created(id));
    }

    fn remove_item(&mut self, id: &str) -> Item {
        let index = self.items.iter().position(|item| item.id == id).unwrap();
        let item = self.items.remove(index);
        self.log(&item.folder, Change::Deleted(id.into()));
        item
    }

    /// The parent of the folder `id`, or the root.
    fn parent_of(&self, id: &str) -> String {
        self.folders
            .iter()
            .find(|folder| folder.id == id)
            .map_or_else(|| ROOT.to_owned(), |folder| folder.parent.clone())
    }

    /// Queues the events of one change for every subscription, and sends
    /// what waits on the connections open for events.
    fn notify(&mut self, events: Vec<String>) {
        for subscription in self.subscriptions.values_mut() {
            subscription.waiting.extend(events.iter().cloned());
        }
        self.flush();
    }

    /// The event that tells of the folder `id`'s counts, as Exchange sends
    /// after each change of its items.
    fn counts_event(&self, id: &str) -> String {
        let unread = self
            .items
            .iter()
            .filter(|item| item.folder == id && !item.is_read)
            .count();
        folder_event("ModifiedEvent", id, &self.parent_of(id), Some(unread))
    }

    /// Sends the events waiting on the connections open for them, at most 50
    /// in one notification as Exchange sends them. Without one they wait for
    /// the next.
    fn flush(&mut self) {
        if self.held_back {
            return;
        }
        for (id, subscription) in &mut self.subscriptions {
            let open = subscription.stream.as_ref();
            let Some(stream) = open.filter(|stream| !stream.is_closed()) else {
                continue;
            };
            for events in subscription.waiting.chunks(50) {
                let _ = stream.send(Chunk::Data(notification(id, &events.concat())));
            }
            subscription.waiting.clear();
        }
    }

    fn subscribe(&mut self, operation: &Element) -> Reply {
        let request = operation
            .child("StreamingSubscriptionRequest")
            .expect("a streaming subscription");
        assert_eq!(request.attribute("SubscribeToAllFolders"), Some("true"));
        assert!(request.child("FolderIds").is_none());
        let id = self.new_id("sub");
        self.subscribed += 1;
        self.subscriptions
            .insert(id.clone(), Subscription::default());
        let message = success(
            "Subscribe",
            &format!("<m:SubscriptionId>{id}</m:SubscriptionId>"),
        );
        // The Mailbox server it's on, which each subscription names anew.
        let cookie = format!(
            "{AFFINITY_COOKIE}=mbx{}.example.com~1942062522; path=/; secure; HttpOnly",
            self.subscribed
        );
        Reply::new(200, &envelope_of("Subscribe", &message)).header("Set-Cookie", &cookie)
    }

    /// Opens a connection for the events of a subscription, which takes
    /// over from the one open before.
    fn stream_events(&mut self, operation: &Element) -> Reply {
        let id = operation
            .grandchild("SubscriptionIds", "SubscriptionId")
            .map(Element::text)
            .expect("a subscription id")
            .to_owned();
        let minutes = operation
            .text_of("ConnectionTimeout")
            .and_then(|minutes| minutes.parse::<u8>().ok())
            .expect("a connection timeout");
        assert!((1..=30).contains(&minutes));
        let Some(subscription) = self.subscriptions.get_mut(&id) else {
            let (sender, receiver) = mpsc::unbounded_channel();
            let _ = sender.send(Chunk::Data(streamed(&streaming_error(
                "ErrorSubscriptionNotFound",
            ))));
            return Reply::streamed(receiver);
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        if let Some(before) = subscription.stream.replace(sender.clone()) {
            let replaced = streaming_error("ErrorNewEventStreamConnectionOpened");
            let _ = before.send(Chunk::Data(streamed(&replaced)));
            let _ = before.send(Chunk::End);
        }
        if self.held_back {
            return Reply::streamed(receiver);
        }
        let open = success(
            "GetStreamingEvents",
            "<m:ConnectionStatus>OK</m:ConnectionStatus>",
        );
        let _ = sender.send(Chunk::Data(format!(
            r#"<?xml version="1.0" encoding="utf-8"?>{}"#,
            streamed(&open)
        )));
        self.flush();
        Reply::streamed(receiver)
    }

    fn unsubscribe(&mut self, operation: &Element) -> String {
        let id = operation
            .text_of("SubscriptionId")
            .expect("a subscription id");
        match self.subscriptions.remove(id) {
            Some(subscription) => {
                if let Some(stream) = subscription.stream {
                    let _ = stream.send(Chunk::End);
                }
                success("Unsubscribe", "")
            }
            None => refused("Unsubscribe", "ErrorSubscriptionNotFound"),
        }
    }

    /// The folder the first child of `container` names, by id or as a
    /// well-known one, when the mailbox has it.
    fn folder_named(&self, container: Option<&Element>) -> Option<String> {
        let reference = container?.children.first()?;
        let id = reference.attribute("Id")?;
        let id = match reference.name.as_str() {
            "DistinguishedFolderId" => self.distinguished.get(id)?.clone(),
            _ => id.to_owned(),
        };
        (id == ROOT || self.folders.iter().any(|folder| folder.id == id)).then_some(id)
    }

    fn log(&mut self, folder: &str, change: Change) {
        let stands = self.clock_stands;
        let (changed, deleted) = self.values.entry(folder.to_owned()).or_default();
        match change {
            Change::Created(_) | Change::Updated(_) if !stands => *changed += 1,
            Change::Deleted(_) => *deleted += 1,
            _ => {}
        }
        self.item_logs
            .entry(folder.to_owned())
            .or_default()
            .push(change);
    }

    /// The response code that turns down a change to the item `id`, if any.
    fn refusal_of(&mut self, id: &str) -> Option<String> {
        if self.stopped {
            return Some("ErrorBatchProcessingStopped".into());
        }
        let mut refused = self.refused_items.iter();
        let at = refused.position(|(item, ..)| item == id)?;
        let (_, code, stops) = self.refused_items.remove(at);
        self.stopped = stops;
        Some(code)
    }

    fn update_items(&mut self, operation: &Element) -> Vec<String> {
        let suppress = operation.attribute("SuppressReadReceipts") == Some("true");
        operation
            .child("ItemChanges")
            .expect("item changes")
            .children_named("ItemChange")
            .map(|change| self.update_item(change, suppress))
            .collect()
    }

    fn update_item(&mut self, change: &Element, suppress: bool) -> String {
        let reference = change.child("ItemId").expect("an item id");
        let id = reference.attribute("Id").unwrap().to_owned();
        if let Some(code) = self.refusal_of(&id) {
            return error("UpdateItem", &code, "Items");
        }
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return error("UpdateItem", "ErrorItemNotFound", "Items");
        };
        if self.keys_required {
            match reference.attribute("ChangeKey") {
                None => {
                    return error(
                        "UpdateItem",
                        "ErrorChangeKeyRequiredForWriteOperations",
                        "Items",
                    );
                }
                Some(key) if key != self.items[index].key() => {
                    return error("UpdateItem", "ErrorStaleObject", "Items");
                }
                Some(_) => {}
            }
        }
        let (mut read, mut flagged) = (None, None);
        let mut flag_status = self.items[index].flag_status.clone();
        for update in &change.child("Updates").expect("updates").children {
            let field = update
                .child("FieldURI")
                .and_then(|uri| uri.attribute("FieldURI"));
            let tag = update
                .child("ExtendedFieldURI")
                .and_then(|uri| uri.attribute("PropertyTag"));
            let message = update.child("Message");
            match (update.name.as_str(), field, tag) {
                ("SetItemField", Some("message:IsRead"), _) => {
                    read =
                        Some(message.and_then(|message| message.text_of("IsRead")) == Some("true"));
                }
                ("SetItemField", Some("item:Flag"), _) => {
                    let status = message
                        .and_then(|message| message.grandchild("Flag", "FlagStatus"))
                        .map(Element::text);
                    flagged = Some(status == Some("Flagged"));
                }
                ("SetItemField", None, Some("0x1090")) => {
                    flag_status = message
                        .and_then(|message| message.grandchild("ExtendedProperty", "Value"))
                        .map(|value| value.text().to_owned());
                }
                ("DeleteItemField", None, Some("0x1090")) => flag_status = None,
                other => panic!("the fake mailbox doesn't make the update {other:?}"),
            }
        }
        let item = &mut self.items[index];
        item.flag_status = flag_status;
        if let Some(flagged) = flagged {
            item.flagged = flagged;
        }
        // Marking read sends the receipt its sender asked for, unless
        // asked not to.
        let mut receipt = false;
        if let Some(read) = read {
            item.is_read = read;
            if read && !suppress && item.receipt_pending() {
                item.message_flags = item.message_flags.map(|flags| flags & !NOTIFY_READ);
                receipt = true;
            }
        }
        item.version += 1;
        let (folder, key) = (item.folder.clone(), item.key());
        if receipt {
            self.receipts.push(id.clone());
        }
        let change = match (read, flagged) {
            (Some(read), None) => Change::Read(id.clone(), read),
            _ => Change::Updated(id.clone()),
        };
        self.log(&folder, change);
        success(
            "UpdateItem",
            &format!(
                r#"<m:Items><t:Message><t:ItemId Id="{}" ChangeKey="{key}"/></t:Message></m:Items>"#,
                xml::escape(&id)
            ),
        )
    }

    fn move_items(&mut self, operation: &Element) -> Vec<String> {
        let to = self.folder_named(operation.child("ToFolderId"));
        let new_ids = operation.text_of("ReturnNewItemIds") == Some("true");
        operation
            .child("ItemIds")
            .expect("item ids")
            .children_named("ItemId")
            .map(|reference| {
                let id = reference.attribute("Id").unwrap();
                if let Some(code) = self.refusal_of(id) {
                    return error("MoveItem", &code, "Items");
                }
                let Some(to) = to.clone() else {
                    return error("MoveItem", "ErrorToFolderNotFound", "Items");
                };
                let Some(index) = self.items.iter().position(|item| item.id == id) else {
                    return error("MoveItem", "ErrorItemNotFound", "Items");
                };
                let mut item = self.items.remove(index);
                self.log(&item.folder.clone(), Change::Deleted(id.to_owned()));
                item.id = self.new_id("n");
                item.folder = to.clone();
                item.version += 1;
                let (new_id, key) = (item.id.clone(), item.key());
                self.items.push(item);
                self.log(&to, Change::Created(new_id.clone()));
                let items = if new_ids {
                    format!(
                        r#"<m:Items><t:Message><t:ItemId Id="{new_id}" ChangeKey="{key}"/></t:Message></m:Items>"#
                    )
                } else {
                    "<m:Items/>".to_owned()
                };
                success("MoveItem", &items)
            })
            .collect()
    }

    fn delete_items(&mut self, operation: &Element) -> Vec<String> {
        let how = operation.attribute("DeleteType").expect("a delete type");
        let suppress = operation.attribute("SuppressReadReceipts") == Some("true");
        operation
            .child("ItemIds")
            .expect("item ids")
            .children_named("ItemId")
            .map(|reference| {
                let id = reference.attribute("Id").unwrap();
                if let Some(code) = self.refusal_of(id) {
                    return error("DeleteItem", &code, "Items");
                }
                let Some(index) = self.items.iter().position(|item| item.id == id) else {
                    return error("DeleteItem", "ErrorItemNotFound", "Items");
                };
                let item = self.items.remove(index);
                // Unread mail deleted tells the sender who asked, unless
                // asked not to.
                if !item.is_read && item.receipt_pending() && !suppress {
                    self.receipts.push(id.to_owned());
                }
                self.log(&item.folder, Change::Deleted(id.to_owned()));
                self.deletions.push((id.to_owned(), how.to_owned()));
                success("DeleteItem", "")
            })
            .collect()
    }

    fn empty_folder(&mut self, operation: &Element) -> String {
        let how = operation.attribute("DeleteType").expect("a delete type");
        let Some(folder) = self.folder_named(operation.child("FolderIds")) else {
            return error("EmptyFolder", "ErrorFolderNotFound", "Folders");
        };
        let ids = self
            .items
            .iter()
            .filter(|item| item.folder == folder)
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        self.items.retain(|item| item.folder != folder);
        for id in ids {
            self.log(&folder, Change::Deleted(id.clone()));
            self.deletions.push((id, how.to_owned()));
        }
        success("EmptyFolder", "")
    }

    fn find_items(&self, operation: &Element) -> String {
        let Some(folder) = self.folder_named(operation.child("ParentFolderIds")) else {
            return error("FindItem", "ErrorFolderNotFound", "RootFolder");
        };
        let limit = operation
            .child("IndexedPageItemView")
            .and_then(|view| view.attribute("MaxEntriesReturned"))
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(usize::MAX);
        let restriction = operation
            .child("Restriction")
            .and_then(|restriction| restriction.children.first());
        let found = self
            .items
            .iter()
            .filter(|item| item.folder == folder)
            .filter(|item| restriction.is_none_or(|restriction| meets(item, restriction)))
            .collect::<Vec<_>>();
        let page = &found[..found.len().min(limit)];
        let items = page
            .iter()
            .map(|item| {
                format!(
                    r#"<t:{element}><t:ItemId Id="{id}" ChangeKey="{key}"/></t:{element}>"#,
                    element = item.element,
                    id = xml::escape(&item.id),
                    key = item.key()
                )
            })
            .collect::<String>();
        success(
            "FindItem",
            &format!(
                concat!(
                    r#"<m:RootFolder IndexedPagingOffset="{shown}" TotalItemsInView="{total}" "#,
                    r#"IncludesLastItemInRange="{last}"><t:Items>{items}</t:Items></m:RootFolder>"#,
                ),
                shown = page.len(),
                total = found.len(),
                last = page.len() == found.len(),
                items = items
            ),
        )
    }

    fn create_items(&mut self, operation: &Element) -> Vec<String> {
        let disposition = operation.attribute("MessageDisposition");
        let folder = operation.child("SavedItemFolderId");
        let saved_in = self.folder_named(folder);
        if folder.is_some() && saved_in.is_none() {
            return vec![error("CreateItem", "ErrorFolderNotFound", "Items")];
        }
        operation
            .child("Items")
            .expect("items")
            .children
            .iter()
            .map(|item| match item.name.as_str() {
                "SuppressReadReceipt" => self.suppress(item, disposition),
                "Message" => self.create_message(item, disposition, saved_in.clone()),
                other => panic!("the fake mailbox doesn't make a {other}"),
            })
            .collect()
    }

    fn suppress(&mut self, request: &Element, disposition: Option<&str>) -> String {
        assert_eq!(
            disposition, None,
            "a SuppressReadReceipt names no disposition"
        );
        let reference = request.child("ReferenceItemId").expect("a reference");
        let id = reference.attribute("Id").unwrap().to_owned();
        let junk = self.distinguished.get("junkemail").cloned();
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return error("CreateItem", "ErrorItemNotFound", "Items");
        };
        if reference.attribute("ChangeKey") != Some(item.key().as_str()) {
            return error("CreateItem", "ErrorStaleObject", "Items");
        }
        if !item.receipt_pending() || junk.as_ref() == Some(&item.folder) {
            return error("CreateItem", "ErrorReadReceiptNotPending", "Items");
        }
        item.message_flags = item.message_flags.map(|flags| flags & !NOTIFY_READ);
        item.version += 1;
        let folder = item.folder.clone();
        self.suppressed.push(id.clone());
        self.log(&folder, Change::Updated(id));
        success("CreateItem", "<m:Items/>")
    }

    fn create_message(
        &mut self,
        request: &Element,
        disposition: Option<&str>,
        saved_in: Option<String>,
    ) -> String {
        let mime = request
            .text_of("MimeContent")
            .map(|mime| String::from_utf8(BASE64.decode(mime).unwrap()).unwrap())
            .expect("MIME content");
        let extended = |tag: &str| {
            request
                .children_named("ExtendedProperty")
                .find(|property| {
                    property
                        .child("ExtendedFieldURI")
                        .and_then(|uri| uri.attribute("PropertyTag"))
                        == Some(tag)
                })
                .and_then(|property| property.text_of("Value"))
                .map(str::to_owned)
        };
        let subject = header_of(&mime, "Subject").unwrap_or_default();
        let message_id = header_of(&mime, "Message-ID").unwrap_or_default();
        let mut item = Item {
            id: String::new(),
            folder: String::new(),
            element: "Message",
            listed_as: None,
            subject,
            // The address alone, as the server gives it.
            from: header_of(&mime, "From")
                .map(|from| match (from.find('<'), from.rfind('>')) {
                    (Some(start), Some(end)) if start < end => from[start + 1..end].to_owned(),
                    _ => from,
                })
                .unwrap_or_default(),
            received: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            is_read: true,
            is_draft: false,
            flagged: false,
            message_id,
            mime: mime.clone(),
            version: 1,
            message_flags: None,
            flag_status: None,
            delivered: false,
            properties: None,
        };
        match disposition {
            Some(how @ ("SendAndSaveCopy" | "SendOnly")) => {
                let saved = how == "SendAndSaveCopy";
                let bcc = request
                    .child("BccRecipients")
                    .map(|recipients| {
                        recipients
                            .children_named("Mailbox")
                            .filter_map(|mailbox| mailbox.text_of("EmailAddress"))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                self.sent.push(Sent {
                    mime,
                    bcc,
                    class: request.text_of("ItemClass").map(str::to_owned),
                    saved,
                });
                if saved {
                    item.folder =
                        saved_in.unwrap_or_else(|| self.distinguished["sentitems"].clone());
                    self.add(item);
                }
                // A message sent gives no id back.
                success("CreateItem", "<m:Items/>")
            }
            Some("SaveOnly") => {
                if self.delivery_time_refused && extended("0x0E06").is_some() {
                    return error("CreateItem", "ErrorInvalidPropertySet", "Items");
                }
                // Without its flags, a message saved is a draft.
                let flags = extended("0x0E07").and_then(|flags| flags.parse::<u32>().ok());
                item.is_read = flags.is_some_and(|flags| flags & 1 != 0);
                item.is_draft = flags.is_none();
                item.message_flags = flags;
                if let Some(received) = extended("0x0E06") {
                    item.received = received;
                }
                item.flagged =
                    request.grandchild("Flag", "FlagStatus").map(Element::text) == Some("Flagged");
                item.folder = saved_in.unwrap_or_else(|| self.distinguished["drafts"].clone());
                let (id, key) = self.add(item);
                success(
                    "CreateItem",
                    &format!(
                        r#"<m:Items><t:Message><t:ItemId Id="{id}" ChangeKey="{key}"/></t:Message></m:Items>"#
                    ),
                )
            }
            _ => error("CreateItem", "ErrorMessageDispositionRequired", "Items"),
        }
    }

    /// Adds `item` under a new id, and returns the id and change key.
    fn add(&mut self, mut item: Item) -> (String, String) {
        item.id = self.new_id("n");
        let (id, key, folder) = (item.id.clone(), item.key(), item.folder.clone());
        self.items.push(item);
        self.log(&folder, Change::Created(id.clone()));
        (id, key)
    }

    fn create_folder(&mut self, operation: &Element) -> String {
        let Some(parent) = self.folder_named(operation.child("ParentFolderId")) else {
            return error("CreateFolder", "ErrorParentFolderNotFound", "Folders");
        };
        let folder = operation.grandchild("Folders", "Folder").expect("a folder");
        assert_eq!(folder.text_of("FolderClass"), Some("IPF.Note"));
        let name = folder.text_of("DisplayName").expect("a name").to_owned();
        if self
            .folders
            .iter()
            .any(|folder| folder.parent == parent && folder.name.eq_ignore_ascii_case(&name))
        {
            return error("CreateFolder", "ErrorFolderExists", "Folders");
        }
        let id = self.new_id("f-n");
        self.folders.push(Folder {
            id: id.clone(),
            parent,
            name,
            element: "Folder",
            class: "IPF.Note",
            hidden: false,
        });
        self.folder_log.push(Change::Created(id.clone()));
        success(
            "CreateFolder",
            &format!(
                r#"<m:Folders><t:Folder><t:FolderId Id="{id}" ChangeKey="c"/></t:Folder></m:Folders>"#
            ),
        )
    }

    fn update_folder(&mut self, operation: &Element) -> String {
        let change = operation
            .grandchild("FolderChanges", "FolderChange")
            .expect("a folder change");
        let reference = change.child("FolderId").expect("a folder id");
        let id = reference.attribute("Id").unwrap().to_owned();
        if reference.attribute("ChangeKey").is_none() {
            return error(
                "UpdateFolder",
                "ErrorChangeKeyRequiredForWriteOperations",
                "Folders",
            );
        }
        let name = change
            .grandchild("Updates", "SetFolderField")
            .and_then(|update| update.grandchild("Folder", "DisplayName"))
            .map(|name| name.text().to_owned())
            .expect("a new name");
        let Some(index) = self.folders.iter().position(|folder| folder.id == id) else {
            return error("UpdateFolder", "ErrorFolderNotFound", "Folders");
        };
        let parent = self.folders[index].parent.clone();
        if self.folders.iter().any(|folder| {
            folder.id != id && folder.parent == parent && folder.name.eq_ignore_ascii_case(&name)
        }) {
            return error("UpdateFolder", "ErrorFolderExists", "Folders");
        }
        self.folders[index].name = name;
        self.folder_log.push(Change::Updated(id.clone()));
        success(
            "UpdateFolder",
            &format!(
                r#"<m:Folders><t:Folder><t:FolderId Id="{id}" ChangeKey="c"/></t:Folder></m:Folders>"#
            ),
        )
    }

    fn delete_folder(&mut self, operation: &Element) -> String {
        let how = operation.attribute("DeleteType").expect("a delete type");
        let id = operation
            .grandchild("FolderIds", "FolderId")
            .and_then(|id| id.attribute("Id"))
            .expect("a folder id")
            .to_owned();
        if !self.folders.iter().any(|folder| folder.id == id) {
            return error("DeleteFolder", "ErrorFolderNotFound", "Folders");
        }
        // The folder goes with the folders in it.
        let mut gone = vec![id];
        let mut index = 0;
        while index < gone.len() {
            let parent = gone[index].clone();
            gone.extend(
                self.folders
                    .iter()
                    .filter(|folder| folder.parent == parent)
                    .map(|folder| folder.id.clone()),
            );
            index += 1;
        }
        self.folders.retain(|folder| !gone.contains(&folder.id));
        self.items.retain(|item| !gone.contains(&item.folder));
        for id in gone {
            self.item_logs.remove(&id);
            self.folder_log.push(Change::Deleted(id.clone()));
            self.deletions.push((id, how.to_owned()));
        }
        success("DeleteFolder", "")
    }

    /// How many messages the folder `id` holds, when mail in it last changed
    /// and how many were deleted from it.
    fn values_of(&self, id: &str) -> String {
        let (changed, deleted) = self.values.get(id).copied().unwrap_or_default();
        let total = self.items.iter().filter(|item| item.folder == id).count();
        let extended = |tag: &str, kind: &str, value: String| {
            format!(
                concat!(
                    "<t:ExtendedProperty>",
                    r#"<t:ExtendedFieldURI PropertyTag="{tag}" PropertyType="{kind}"/>"#,
                    "<t:Value>{value}</t:Value></t:ExtendedProperty>",
                ),
                tag = tag,
                kind = kind,
                value = value,
            )
        };
        let mut values = format!("<t:TotalCount>{total}</t:TotalCount>");
        if !self.clockless {
            let time = format!("2026-12-19T09:{:02}:{:02}Z", changed / 60, changed % 60);
            values += &extended("0x670a", "SystemTime", time);
        }
        if !self.deletions_untold {
            values += &extended("0x670b", "Integer", deleted.to_string());
        }
        values
    }

    fn get_folder(&self, operation: &Element) -> Vec<String> {
        let ids = operation.child("FolderIds").expect("folder ids");
        let asks = |name| {
            operation
                .child("FolderShape")
                .and_then(|shape| shape.child("AdditionalProperties"))
                .is_some_and(|properties| {
                    properties
                        .children_named("FieldURI")
                        .any(|uri| uri.attribute("FieldURI") == Some(name))
                })
        };
        let (counts, total) = (asks("folder:UnreadCount"), asks("folder:TotalCount"));
        ids.children
            .iter()
            .map(|id| {
                let wanted = id.attribute("Id").unwrap();
                let folder_id = match id.name.as_str() {
                    "DistinguishedFolderId" => self.distinguished.get(wanted).cloned(),
                    _ => Some(wanted.to_owned()),
                };
                let folder = folder_id.as_deref().and_then(|folder_id| {
                    (folder_id == ROOT)
                        .then(|| Folder {
                            id: ROOT.into(),
                            parent: String::new(),
                            name: "Top of Information Store".into(),
                            element: "Folder",
                            class: "IPF.Note",
                            hidden: false,
                        })
                        .or_else(|| {
                            self.folders
                                .iter()
                                .find(|folder| folder.id == folder_id)
                                .cloned()
                        })
                });
                let Some(folder) = folder else {
                    return error("GetFolder", "ErrorFolderNotFound", "Folders");
                };
                let element = folder.element;
                let properties = if id.name == "DistinguishedFolderId" {
                    String::new()
                } else if counts {
                    let unread = self
                        .items
                        .iter()
                        .filter(|item| item.folder == folder.id && !item.is_read)
                        .count();
                    let mut properties = String::new();
                    if total {
                        properties = self.values_of(&folder.id);
                    }
                    format!("<t:UnreadCount>{unread}</t:UnreadCount>{properties}")
                } else {
                    format!(
                        concat!(
                            r#"<t:ParentFolderId Id="{parent}" ChangeKey="c"/>"#,
                            "<t:FolderClass>{class}</t:FolderClass>",
                            "<t:DisplayName>{name}</t:DisplayName>",
                            "<t:ExtendedProperty>",
                            r#"<t:ExtendedFieldURI PropertyTag="0x10f4" PropertyType="Boolean"/>"#,
                            "<t:Value>{hidden}</t:Value></t:ExtendedProperty>",
                        ),
                        parent = xml::escape(&folder.parent),
                        class = folder.class,
                        name = xml::escape(&folder.name),
                        hidden = folder.hidden,
                    )
                };
                success(
                    "GetFolder",
                    &format!(
                        concat!(
                            "<m:Folders><t:{element}>",
                            r#"<t:FolderId Id="{id}" ChangeKey="c"/>{properties}"#,
                            "</t:{element}></m:Folders>",
                        ),
                        element = element,
                        id = xml::escape(&folder.id),
                        properties = properties,
                    ),
                )
            })
            .collect()
    }

    /// The epoch and position a sync state names, unless it's of an older
    /// epoch, or not one this mailbox gave out.
    fn position(&self, state: Option<&str>, prefix: &str) -> Result<Option<usize>, ()> {
        let Some(state) = state else {
            return Ok(None);
        };
        let (epoch, position) = state
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once(':'))
            .ok_or(())?;
        if epoch.parse::<u32>().map_err(drop)? != self.epoch {
            return Err(());
        }
        position.parse().map(Some).map_err(drop)
    }

    fn sync_hierarchy(&self, operation: &Element) -> String {
        let Ok(from) = self.position(operation.text_of("SyncState"), "H") else {
            return error(
                "SyncFolderHierarchy",
                "ErrorInvalidSyncStateData",
                "Changes",
            );
        };
        let changes = match from {
            // Every folder, as a first sync gets them.
            None => self
                .folders
                .iter()
                .map(|folder| create("Create", folder.element, "FolderId", &folder.id, "c", ""))
                .collect::<String>(),
            Some(from) => self.folder_log[from..]
                .iter()
                .map(|change| match change {
                    Change::Created(id) | Change::Updated(id) => {
                        let element = self
                            .folders
                            .iter()
                            .find(|folder| &folder.id == id)
                            .map_or("Folder", |folder| folder.element);
                        let name = if matches!(change, Change::Created(_)) {
                            "Create"
                        } else {
                            "Update"
                        };
                        create(name, element, "FolderId", id, "c", "")
                    }
                    Change::Deleted(id) => {
                        format!(
                            r#"<t:Delete><t:FolderId Id="{}"/></t:Delete>"#,
                            xml::escape(id)
                        )
                    }
                    Change::Read(..) => String::new(),
                })
                .collect(),
        };
        success(
            "SyncFolderHierarchy",
            &format!(
                concat!(
                    "<m:SyncState>H{epoch}:{position}</m:SyncState>",
                    "<m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange>",
                    "<m:Changes>{changes}</m:Changes>",
                ),
                epoch = self.epoch,
                position = self.folder_log.len(),
                changes = changes,
            ),
        )
    }

    /// Item changes come in pages. A first sync lists the items there, newest
    /// first, in pages of their own (`L` states), then goes on from the end
    /// of the folder's log as it was when the listing started.
    fn sync_items(&self, operation: &Element) -> String {
        let folder = operation
            .child("SyncFolderId")
            .and_then(|id| id.child("FolderId"))
            .and_then(|id| id.attribute("Id"))
            .expect("a folder id")
            .to_owned();
        if !self.folders.iter().any(|known| known.id == folder) {
            return error("SyncFolderItems", "ErrorSyncFolderNotFound", "Changes");
        }
        let empty = Vec::new();
        let log = self.item_logs.get(&folder).unwrap_or(&empty);
        let state = operation.text_of("SyncState");
        let listing = state.and_then(|state| state.strip_prefix('L'));
        let invalid = || error("SyncFolderItems", "ErrorInvalidSyncStateData", "Changes");
        let (changes, next, last) = match listing {
            // A listing: `L{epoch}:{offset}@{log length}`.
            Some(rest) => {
                let Some((head, end)) = rest.split_once('@') else {
                    return invalid();
                };
                let Ok(Some(offset)) = self.position(Some(head), "") else {
                    return invalid();
                };
                self.listing_page(&folder, offset, end.parse().unwrap())
            }
            None => match self.position(state, "I") {
                Err(()) => return invalid(),
                Ok(None) => self.listing_page(&folder, 0, log.len()),
                Ok(Some(from)) => {
                    let to = log.len().min(from + self.page);
                    let changes = log[from..to]
                        .iter()
                        // Those that came since the state are no loss to it.
                        .filter(|change| match change {
                            Change::Deleted(id) => has_item(&log[..from], id),
                            _ => true,
                        })
                        .map(|change| self.item_change(change))
                        .collect::<String>();
                    (changes, format!("I{}:{to}", self.epoch), to == log.len())
                }
            },
        };
        success(
            "SyncFolderItems",
            &format!(
                concat!(
                    "<m:SyncState>{next}</m:SyncState>",
                    "<m:IncludesLastItemInRange>{last}</m:IncludesLastItemInRange>",
                    "<m:Changes>{changes}</m:Changes>",
                ),
                next = next,
                last = last,
                changes = changes,
            ),
        )
    }

    fn listing_page(&self, folder: &str, offset: usize, end: usize) -> (String, String, bool) {
        let mut items = self
            .items
            .iter()
            .filter(|item| item.folder == folder)
            .collect::<Vec<_>>();
        items.sort_by(|a, b| b.received.cmp(&a.received));
        let to = items.len().min(offset + self.page);
        let changes = items[offset.min(to)..to]
            .iter()
            .map(|item| {
                let received =
                    format!("<t:DateTimeReceived>{}</t:DateTimeReceived>", item.received);
                create(
                    "Create",
                    item.listed(),
                    "ItemId",
                    &item.id,
                    &item.key(),
                    &received,
                )
            })
            .collect::<String>();
        if to == items.len() {
            (
                changes,
                format!("I{}:{end}", self.epoch),
                end == self.log_len(folder),
            )
        } else {
            (changes, format!("L{}:{to}@{end}", self.epoch), false)
        }
    }

    fn log_len(&self, folder: &str) -> usize {
        self.item_logs.get(folder).map_or(0, Vec::len)
    }

    fn item_change(&self, change: &Change) -> String {
        match change {
            Change::Created(id) | Change::Updated(id) => {
                let name = if matches!(change, Change::Created(_)) {
                    "Create"
                } else {
                    "Update"
                };
                match self.items.iter().find(|item| &item.id == id) {
                    Some(item) => {
                        let received =
                            format!("<t:DateTimeReceived>{}</t:DateTimeReceived>", item.received);
                        create(name, item.listed(), "ItemId", id, &item.key(), &received)
                    }
                    // Gone since, as the server's log keeps only the last
                    // change of each item.
                    None => String::new(),
                }
            }
            Change::Deleted(id) => {
                format!(
                    r#"<t:Delete><t:ItemId Id="{}"/></t:Delete>"#,
                    xml::escape(id)
                )
            }
            Change::Read(id, read) => format!(
                r#"<t:ReadFlagChange><t:ItemId Id="{}"/><t:IsRead>{read}</t:IsRead></t:ReadFlagChange>"#,
                xml::escape(id)
            ),
        }
    }

    /// The messages that answer a GetItem request, or none when an item it
    /// asks for makes the server fail.
    fn get_item(&self, operation: &Element) -> Option<Vec<String>> {
        let shape = operation.child("ItemShape").expect("an item shape");
        let mime = shape.text_of("IncludeMimeContent") == Some("true");
        let asked = shape
            .child("AdditionalProperties")
            .into_iter()
            .flat_map(|properties| &properties.children)
            .filter_map(|uri| match uri.name.as_str() {
                "FieldURI" => uri.attribute("FieldURI"),
                "ExtendedFieldURI" => uri.attribute("PropertyTag"),
                _ => None,
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let described = asked.iter().any(|property| property == "item:Body");
        let mut stopped = false;
        operation
            .child("ItemIds")
            .expect("item ids")
            .children_named("ItemId")
            .map(|id| {
                if stopped {
                    return Some(error("GetItem", "ErrorBatchProcessingStopped", "Items"));
                }
                let id = id.attribute("Id").unwrap();
                let Some(item) = self.items.iter().find(|item| item.id == id) else {
                    return Some(error("GetItem", "ErrorItemNotFound", "Items"));
                };
                if let Some(damage) = self.damaged.get(id)
                    && damage
                        .property
                        .as_ref()
                        .is_none_or(|property| asked.contains(property))
                {
                    let code = damage.code.as_deref()?;
                    stopped = damage.stops;
                    return Some(error("GetItem", code, "Items"));
                }
                // Properties an item of its kind lacks turn the request down.
                let lacks = |property: &str| match item.element {
                    "Item" => property.starts_with("message:"),
                    "PostItem" => property.ends_with("Recipients"),
                    _ => false,
                };
                if asked.iter().any(|property| lacks(property)) {
                    return Some(error("GetItem", "ErrorInvalidPropertyRequest", "Items"));
                }
                let body = if mime {
                    format!(
                        r#"<t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent><t:ItemId Id="{}"/>"#,
                        BASE64.encode(&item.mime),
                        xml::escape(&item.id)
                    )
                } else if let Some(properties) = &item.properties {
                    let (before, after) = match properties.split_once("<t:Body ") {
                        Some((before, body)) if !described => {
                            (before, body.split_once("</t:Body>").unwrap().1)
                        }
                        _ => (properties.as_str(), ""),
                    };
                    let folder = if asked.iter().any(|property| property == "item:ParentFolderId") {
                        let id = xml::escape(&item.folder);
                        format!(r#"<t:ParentFolderId Id="{id}" ChangeKey="c"/>"#)
                    } else {
                        String::new()
                    };
                    format!(
                        r#"<t:ItemId Id="{}" ChangeKey="{}"/>{folder}{before}{after}"#,
                        xml::escape(&item.id),
                        item.key()
                    )
                } else {
                    item_properties(item, &asked)
                };
                Some(success(
                    "GetItem",
                    &format!(
                        "<m:Items><t:{element}>{body}</t:{element}></m:Items>",
                        element = item.element
                    ),
                ))
            })
            .collect()
    }
}

fn item_properties(item: &Item, asked: &[String]) -> String {
    let wants = |property: &str| asked.iter().any(|asked| asked == property);
    let mut properties = format!(
        concat!(
            r#"<t:ItemId Id="{id}" ChangeKey="{key}"/><t:ParentFolderId Id="{folder}" ChangeKey="c"/>"#,
            "<t:ItemClass>{class}</t:ItemClass><t:Subject>{subject}</t:Subject>",
            "<t:DateTimeReceived>{received}</t:DateTimeReceived>",
            "<t:DateTimeSent>{received}</t:DateTimeSent><t:Size>{size}</t:Size>",
            "<t:HasAttachments>false</t:HasAttachments><t:Importance>Normal</t:Importance>",
            "<t:IsDraft>{draft}</t:IsDraft>",
            "<t:Flag><t:FlagStatus>{flag}</t:FlagStatus></t:Flag>",
        ),
        id = xml::escape(&item.id),
        key = item.key(),
        folder = xml::escape(&item.folder),
        class = match item.element {
            "PostItem" => "IPM.Post",
            "Item" => "IPM.Note.Custom",
            _ => "IPM.Note",
        },
        subject = xml::escape(&item.subject),
        received = item.received,
        size = item.size(),
        draft = item.is_draft,
        flag = if item.flagged {
            "Flagged"
        } else {
            "NotFlagged"
        },
    );
    if wants("message:IsRead") {
        properties.push_str(&format!(
            concat!(
                "<t:IsRead>{read}</t:IsRead>",
                "<t:From><t:Mailbox><t:Name>Ana</t:Name><t:EmailAddress>{from}</t:EmailAddress>",
                "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:From>",
                "<t:InternetMessageId>{message_id}</t:InternetMessageId>",
            ),
            read = item.is_read,
            from = xml::escape(&item.from),
            message_id = xml::escape(&item.message_id),
        ));
    }
    if wants("message:ToRecipients") {
        properties.push_str(concat!(
            "<t:ToRecipients><t:Mailbox><t:EmailAddress>me@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:ToRecipients>",
        ));
    }
    // Answers give tags in hexadecimal, as servers do.
    if item.delivered && wants("0x007D") {
        let block = item.mime.split("\r\n\r\n").next().unwrap_or_default();
        properties.push_str(&format!(
            concat!(
                "<t:ExtendedProperty>",
                r#"<t:ExtendedFieldURI PropertyTag="0x7d" PropertyType="String"/>"#,
                "<t:Value>{block}\r\n</t:Value></t:ExtendedProperty>",
            ),
            block = xml::escape(block)
        ));
    }
    if let Some(flags) = item.message_flags.filter(|_| wants("0x0E07")) {
        properties.push_str(&format!(
            concat!(
                "<t:ExtendedProperty>",
                r#"<t:ExtendedFieldURI PropertyTag="0xe07" PropertyType="Integer"/>"#,
                "<t:Value>{flags}</t:Value></t:ExtendedProperty>",
            ),
            flags = flags
        ));
    }
    properties
}

/// A change of a folder or item: `<t:Create><t:Message><t:ItemId/>…`,
/// with its change key.
fn create(
    change: &str,
    element: &str,
    id_element: &str,
    id: &str,
    key: &str,
    more: &str,
) -> String {
    format!(
        r#"<t:{change}><t:{element}><t:{id_element} Id="{id}" ChangeKey="{key}"/>{more}</t:{element}></t:{change}>"#,
        id = xml::escape(id),
    )
}

fn success(operation: &str, content: &str) -> String {
    format!(
        concat!(
            r#"<m:{operation}ResponseMessage ResponseClass="Success">"#,
            "<m:ResponseCode>NoError</m:ResponseCode>{content}",
            "</m:{operation}ResponseMessage>",
        ),
        operation = operation,
        content = content,
    )
}

/// A response message turning a request down with `code`, which says no
/// more.
fn refused(operation: &str, code: &str) -> String {
    format!(
        concat!(
            r#"<m:{operation}ResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>{code}</m:MessageText><m:ResponseCode>{code}</m:ResponseCode>",
            "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>",
            "</m:{operation}ResponseMessage>",
        ),
        operation = operation,
        code = code,
    )
}

fn error(operation: &str, code: &str, empty: &str) -> String {
    let (code, words) = code.split_once(": ").unwrap_or((code, code));
    format!(
        concat!(
            r#"<m:{operation}ResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>{words}</m:MessageText><m:ResponseCode>{code}</m:ResponseCode>",
            "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey><m:{empty}/>",
            "</m:{operation}ResponseMessage>",
        ),
        operation = operation,
        words = words,
        code = code,
        empty = empty,
    )
}

/// Whether the folder of `log` had the item `id` at the end of it.
fn has_item(log: &[Change], id: &str) -> bool {
    log.iter()
        .rev()
        .find_map(|change| match change {
            Change::Created(known) if known == id => Some(true),
            Change::Deleted(known) if known == id => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

/// The answer of a server that failed.
const FAULT: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8"?>"#,
    r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault>"#,
    r#"<faultcode xmlns:a="http://schemas.microsoft.com/exchange/services/2006/types">"#,
    "a:ErrorInternalServerError</faultcode>",
    r#"<faultstring xml:lang="en-US">An internal server error occurred.</faultstring><detail>"#,
    r#"<e:ResponseCode xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">"#,
    "ErrorInternalServerError</e:ResponseCode>",
    r#"<e:Message xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">"#,
    "An internal server error occurred.</e:Message>",
    "</detail></s:Fault></s:Body></s:Envelope>",
);

fn envelope_of(operation: &str, messages: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>"#,
            r#"<m:{operation}Response xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" "#,
            r#"xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">"#,
            "<m:ResponseMessages>{messages}</m:ResponseMessages>",
            "</m:{operation}Response></s:Body></s:Envelope>",
        ),
        operation = operation,
        messages = messages,
    )
}

/// One message of a stream of events, in its envelope as Exchange sends
/// them one after another.
fn streamed(message: &str) -> String {
    format!(
        concat!(
            r#"<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<soap11:Header xmlns:soap11="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<ServerVersionInfo xmlns="http://schemas.microsoft.com/exchange/services/2006/types" "#,
            r#"MajorVersion="15" MinorVersion="2" MajorBuildNumber="1748" MinorBuildNumber="10"/>"#,
            "</soap11:Header>",
            r#"<soap11:Body xmlns:soap11="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<m:GetStreamingEventsResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" "#,
            r#"xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">"#,
            "<m:ResponseMessages>{message}</m:ResponseMessages>",
            "</m:GetStreamingEventsResponse></soap11:Body></Envelope>",
        ),
        message = message,
    )
}

/// A message of a stream of events with `events` for the subscription `id`.
fn notification(id: &str, events: &str) -> String {
    streamed(&success(
        "GetStreamingEvents",
        &format!(
            concat!(
                "<m:Notifications><m:Notification>",
                "<t:SubscriptionId>{id}</t:SubscriptionId>{events}",
                "</m:Notification></m:Notifications>",
            ),
            id = xml::escape(id),
            events = events,
        ),
    ))
}

/// A response message of a stream of events that reports `code` and ends
/// the connection.
fn streaming_error(code: &str) -> String {
    format!(
        concat!(
            r#"<m:GetStreamingEventsResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>{code}</m:MessageText><m:ResponseCode>{code}</m:ResponseCode>",
            "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>",
            "<m:ConnectionStatus>Closed</m:ConnectionStatus>",
            "</m:GetStreamingEventsResponseMessage>",
        ),
        code = code,
    )
}

/// An event of the item `id` in `folder`, as `CreatedEvent`.
fn item_event(kind: &str, id: &str, folder: &str) -> String {
    format!(
        concat!(
            "<t:{kind}><t:TimeStamp>{stamp}</t:TimeStamp>",
            r#"<t:ItemId Id="{id}" ChangeKey="c"/><t:ParentFolderId Id="{folder}" ChangeKey="AQAAAA=="/>"#,
            "</t:{kind}>",
        ),
        kind = kind,
        stamp = STAMP,
        id = xml::escape(id),
        folder = xml::escape(folder),
    )
}

/// The move of an item from `old_folder`, where its id was `old_id`.
fn moved_event(id: &str, folder: &str, old_id: &str, old_folder: &str) -> String {
    format!(
        concat!(
            "<t:MovedEvent><t:TimeStamp>{stamp}</t:TimeStamp>",
            r#"<t:ItemId Id="{id}" ChangeKey="c"/><t:ParentFolderId Id="{folder}" ChangeKey="AQAAAA=="/>"#,
            r#"<t:OldItemId Id="{old_id}" ChangeKey="c"/>"#,
            r#"<t:OldParentFolderId Id="{old_folder}" ChangeKey="AQAAAA=="/>"#,
            "</t:MovedEvent>",
        ),
        stamp = STAMP,
        id = xml::escape(id),
        folder = xml::escape(folder),
        old_id = xml::escape(old_id),
        old_folder = xml::escape(old_folder),
    )
}

/// An event of the folder `id` in `parent`, with its unread count when its
/// counts changed.
fn folder_event(kind: &str, id: &str, parent: &str, unread: Option<usize>) -> String {
    let unread = unread
        .map(|count| format!("<t:UnreadCount>{count}</t:UnreadCount>"))
        .unwrap_or_default();
    format!(
        concat!(
            "<t:{kind}><t:TimeStamp>{stamp}</t:TimeStamp>",
            r#"<t:FolderId Id="{id}" ChangeKey="AQAAAA=="/>"#,
            r#"<t:ParentFolderId Id="{parent}" ChangeKey="AQAAAA=="/>{unread}"#,
            "</t:{kind}>",
        ),
        kind = kind,
        stamp = STAMP,
        id = xml::escape(id),
        parent = xml::escape(parent),
        unread = unread,
    )
}
